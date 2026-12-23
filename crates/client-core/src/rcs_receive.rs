use crate::conversation_merge;
use crate::rcs_media;
use crate::rcs_mirror::{MirrorKey, MirrorSource};
use crate::{
    Client, CommandId, ConversationId, Ctx, DeviceId, Direction, EnvelopePurpose, Error, Inserted,
    MessageId, MessagePayload, MessageRecord, MessageReplySummary, PrivatePayload,
    RcsMediaNotSentReason, RcsMediaOutgoingStatus, RcsMediaReceiveView, RcsMediaSyncState,
    RcsMessageStatus, SendCancellationState, SendCancellationView, Transport, decode, enqueue,
    get_meta, insert_message, insert_message_deferring_suppression, json, next_source_sequence,
    quote_excerpt, set_meta,
};
use peppy_crypto::compaction_hmac;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;

const MAX_DETECTORS_PER_CONVERSATION: i64 = 1_024;
const RCS_PROVIDER_GUARD_BAND_MS: i64 = 120_000;
pub(crate) const RCS_CONSUMED_SWITCH_SIGNAL_PREFIX: &str = "rcs_consumed_switch_signal_v1/";
pub(crate) const RCS_CLAIM_BACKFILL_WINDOW_MS: i64 = 15 * 60 * 1_000;
/// How old a mirrored row may be while the capture still waits for the link to deliver its
/// message. Shorter than the delay before the capture's next pass, so the row is decided then.
const RCS_LINK_DELIVERY_GRACE_MS: i64 = 10_000;
/// How long the capture waits for the link to report back a chat message Peppy itself sent.
const RCS_SENT_ECHO_GRACE_MS: i64 = 120_000;
/// The message box of a received row in the phone's message store.
const PROVIDER_BOX_INBOX: i64 = 1;

/// Link-owned lanes for 1:1 conversations, keyed by Google conversation id. A lane exists only on
/// a mapping revision whose thread passed the one-to-one guard (`rcs_mapping::receive_guarded`).
const LANE_BY_GOOGLE_ONE_TO_ONE: &str = "SELECT o.conversation_id,m.google_conversation_id,o.ownership_generation FROM rcs_lane_ownership o JOIN rcs_conversation_mappings m ON m.peppy_conversation_id=o.conversation_id JOIN metadata owner ON owner.k='rcs_link_owner_google:' || o.conversation_id AND owner.v=m.google_conversation_id JOIN metadata guarded ON guarded.k='rcs_receive_guarded:' || o.conversation_id AND guarded.v=CAST(m.mapping_revision AS TEXT) WHERE m.google_conversation_id=? AND m.invalidated_at_ms IS NULL AND o.owner='link'";
/// Link-owned lanes for group conversations that still receive (Live, Paused, or Proving).
const LANE_BY_GOOGLE_GROUP: &str = "SELECT o.conversation_id,g.google_conversation_id,o.ownership_generation FROM rcs_lane_ownership o JOIN rcs_group_mapping g ON g.conversation_id=o.conversation_id JOIN metadata owner ON owner.k='rcs_link_owner_google:' || o.conversation_id AND owner.v=g.google_conversation_id WHERE g.google_conversation_id=? AND g.state IN ('live','paused','proving') AND o.owner='link'";
/// Every link-owned lane, 1:1 and group, in one list for historical recovery.
pub(crate) const LINK_OWNED_LANES: &str = "SELECT o.conversation_id,m.google_conversation_id,o.ownership_generation FROM rcs_lane_ownership o JOIN rcs_conversation_mappings m ON m.peppy_conversation_id=o.conversation_id JOIN metadata owner ON owner.k='rcs_link_owner_google:' || o.conversation_id AND owner.v=m.google_conversation_id JOIN metadata guarded ON guarded.k='rcs_receive_guarded:' || o.conversation_id AND guarded.v=CAST(m.mapping_revision AS TEXT) WHERE o.owner='link' AND m.invalidated_at_ms IS NULL UNION ALL SELECT o.conversation_id,g.google_conversation_id,o.ownership_generation FROM rcs_lane_ownership o JOIN rcs_group_mapping g ON g.conversation_id=o.conversation_id JOIN metadata owner ON owner.k='rcs_link_owner_google:' || o.conversation_id AND owner.v=g.google_conversation_id WHERE o.owner='link' AND g.state IN ('live','paused','proving') ORDER BY 1";

fn lane_by_google(
    conn: &Connection,
    sql: &str,
    google_conversation_id: &str,
) -> Result<Option<(String, String, i64)>, Error> {
    conn.query_row(sql, [google_conversation_id], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })
    .optional()
    .map_err(Into::into)
}

pub(crate) fn read_lane_by_google(
    conn: &Connection,
    google_conversation_id: &str,
) -> Result<Option<(String, String, i64)>, Error> {
    match lane_by_google(conn, LANE_BY_GOOGLE_ONE_TO_ONE, google_conversation_id)? {
        Some(lane) => Ok(Some(lane)),
        None => lane_by_google(conn, LANE_BY_GOOGLE_GROUP, google_conversation_id),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsReceiveOwner {
    Link,
    Provider,
}

impl RcsReceiveOwner {
    fn code(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Provider => "provider",
        }
    }

    fn from_code(value: &str) -> Result<Self, Error> {
        match value {
            "link" => Ok(Self::Link),
            "provider" => Ok(Self::Provider),
            _ => Err(Error::Database),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsOwnership {
    pub conversation_id: ConversationId,
    pub owner: RcsReceiveOwner,
    pub ownership_generation: u64,
    pub detector_floor: i64,
    pub proof_time_ms: i64,
    pub observed_detector_high_water: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsProviderDetector {
    pub provider_row_id: i64,
    pub provider_thread_id: i64,
    pub provider_type: i64,
    pub observed_at_ms: i64,
    pub observed_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsOwnerUnlinkCutoverCandidate {
    pub conversation_id: ConversationId,
    pub ownership_generation: u64,
    pub lifecycle_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsProviderRow {
    pub provider_row_id: i64,
    pub provider_thread_id: i64,
    pub provider_type: i64,
    pub observed_at_ms: i64,
    pub addresses: Vec<String>,
    pub restricted: bool,
    pub text_only: bool,
    /// The row's transaction id. A mirrored chat row names its Google message id here.
    pub transaction_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsLinkOwnershipClaim {
    pub conversation_id: ConversationId,
    pub google_conversation_id: String,
    pub mapping_revision: u64,
    pub provider_floor: i64,
    pub expected_lifecycle_generation: u64,
    pub expected_link_generation: u64,
    pub expected_session_generation: u64,
    pub expected_context_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsLinkOwnershipClaimOutcome {
    Claimed(RcsOwnership),
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsProviderRowRoute {
    Provider,
    /// The link already delivered this message: the capture leaves the row alone.
    DetectorRecorded,
    Alert,
    /// The row is seconds old and the link has not delivered it yet: ask again on a later pass.
    Defer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsProviderRouteReason {
    NotRestrictedText,
    NotLinkOwned,
    PreProof,
    GuardBand,
    /// The link owns the chat but has not delivered this message, so the capture takes the row.
    LinkLate,
    /// The link owns the chat and the row does not name its Google message id.
    Unidentified,
    /// The link owns the chat and the row carries a picture or another attachment.
    Media,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcsProviderRowRouteResult {
    pub route: RcsProviderRowRoute,
    pub reason: Option<RcsProviderRouteReason>,
}

/// Finds active and historical one-to-one proofs matching the provider's exact addresses.
pub(crate) fn matched_one_to_one_proof_conversations(
    conn: &Connection,
    addresses: &[String],
) -> Result<(BTreeSet<ConversationId>, BTreeSet<ConversationId>), Error> {
    let mut statement = conn.prepare(
        "SELECT m.peppy_conversation_id,p.canonical_participant,p.identity_region,p.own_identity,m.invalidated_at_ms IS NULL
         FROM rcs_conversation_mappings m JOIN rcs_mapping_proofs p
         ON p.peppy_conversation_id=m.peppy_conversation_id AND p.mapping_revision=m.mapping_revision
         WHERE m.class='one_to_one'",
    )?;
    let proofs = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, bool>(4)?,
        ))
    })?;
    let mut active = BTreeSet::new();
    let mut invalidated = BTreeSet::new();
    for proof in proofs {
        let (conversation, participant, region, own, is_active) = proof?;
        let Some(participants) = addresses
            .iter()
            .filter(|address| {
                crate::conversation_match::canonical_address(address, Some(&region))
                    != crate::conversation_match::canonical_address(&own, Some(&region))
            })
            .map(|address| crate::rcs_mapping::canonical_recipient(address))
            .collect::<Option<BTreeSet<_>>>()
        else {
            continue;
        };
        if participants == BTreeSet::from([participant]) {
            let id = conversation.parse().map_err(|_| Error::Database)?;
            if is_active {
                active.insert(id);
            } else {
                invalidated.insert(id);
            }
        }
    }
    Ok((active, invalidated))
}

fn provider_route(reason: RcsProviderRouteReason) -> RcsProviderRowRouteResult {
    RcsProviderRowRouteResult {
        route: RcsProviderRowRoute::Provider,
        reason: Some(reason),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsReceiveCode {
    OwnershipStale,
    ConversationUnproven,
    IdentityConflict,
    CursorInvalid,
    ProviderFloor,
    GatewayUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsProjectedRecord {
    pub google_message_id: String,
    pub google_conversation_id: String,
    pub direction: Direction,
    pub body: String,
    pub sent_at_ms: Option<i64>,
    pub tmp_id: Option<String>,
    /// Other ids Google gives the same message. The copy in the phone's message store carries
    /// one of this message's ids.
    pub alternate_message_ids: Vec<String>,
    pub rcs_reported: bool,
    pub e2ee_reported: Option<bool>,
    /// Gateway-local media references never enter this record. The bounded, sanitized manifest
    /// establishes receive placeholders before the native downloader performs I/O.
    pub attachments: Vec<RcsIncomingAttachment>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RcsIncomingAttachment {
    pub original_index: u32,
    pub media_type: String,
    pub display_name: String,
    pub plaintext_bytes: u64,
    pub too_large: bool,
    /// Opaque Google reference. This is persisted only in the gateway-local SQLCipher task row;
    /// it must never be copied into a message payload or a sync event.
    pub media_ref: String,
}

impl std::fmt::Debug for RcsIncomingAttachment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RcsIncomingAttachment")
            .field("original_index", &self.original_index)
            .field("media_type", &self.media_type)
            .field("display_name", &self.display_name)
            .field("plaintext_bytes", &self.plaintext_bytes)
            .field("too_large", &self.too_large)
            .field("media_ref", &"[redacted]")
            .finish()
    }
}

/// Who sent a group observation, as Google reported it. Only group conversations carry this;
/// a 1:1 observation has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsGroupSender {
    /// Canonical E.164 address of a visible, non-self participant.
    Address(String),
    /// The sender could not be resolved even after one snapshot re-read (I-9).
    UnknownMember,
    /// Sent from another device of this vault; valid only for outgoing observations.
    SelfSent,
}

/// Merges the first page and live record, ordering in-batch parents before their replies.
fn ordered_create_inputs(
    page_inputs: Vec<RcsCreateObservationInput>,
    live_input: Option<RcsCreateObservationInput>,
    now_ms: i64,
) -> Vec<(RcsCreateObservationInput, RcsObservationProvenance)> {
    let mut by_id: BTreeMap<String, (RcsCreateObservationInput, RcsObservationProvenance)> =
        BTreeMap::new();
    for input in page_inputs {
        by_id
            .entry(input.record.google_message_id.clone())
            .or_insert((input, RcsObservationProvenance::Historical));
    }
    if let Some(mut live) = live_input {
        let google_message_id = live.record.google_message_id.clone();
        if let Some((existing, _)) = by_id.remove(&google_message_id) {
            live.reply_to_google_message_id = live
                .reply_to_google_message_id
                .or(existing.reply_to_google_message_id);
            live.status = match (live.status, existing.status) {
                (Some(live), Some(existing)) => {
                    let rank = |status| {
                        status_rank(match status {
                            RcsProjectedStatus::Sending => RcsMessageStatus::Sending,
                            RcsProjectedStatus::Sent => RcsMessageStatus::Sent,
                            RcsProjectedStatus::Failed => RcsMessageStatus::Failed,
                            RcsProjectedStatus::Delivered => RcsMessageStatus::Delivered,
                            RcsProjectedStatus::Read => RcsMessageStatus::Read,
                        })
                    };
                    Some(if rank(live.status) >= rank(existing.status) {
                        live
                    } else {
                        existing
                    })
                }
                (live, existing) => live.or(existing),
            };
        }
        let provenance = if live
            .record
            .sent_at_ms
            .is_none_or(|ms| ms < now_ms.saturating_sub(RCS_CLAIM_BACKFILL_WINDOW_MS))
        {
            RcsObservationProvenance::Historical
        } else {
            RcsObservationProvenance::Live
        };
        by_id.insert(google_message_id, (live, provenance));
    }
    let mut inputs: Vec<_> = by_id.into_values().map(Some).collect();
    let indices: BTreeMap<_, _> = inputs
        .iter()
        .enumerate()
        .map(|(i, item)| (item.as_ref().unwrap().0.record.google_message_id.clone(), i))
        .collect();
    let keys: Vec<_> = inputs
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let (input, provenance) = item.as_ref().unwrap();
            (
                input.record.sent_at_ms.unwrap_or(i64::MAX),
                u8::from(*provenance == RcsObservationProvenance::Live),
                input.record.google_message_id.clone(),
                i,
            )
        })
        .collect();
    let mut children = vec![Vec::new(); inputs.len()];
    let mut indegree = vec![0; inputs.len()];
    for (i, item) in inputs.iter().enumerate() {
        if let Some(parent) = item
            .as_ref()
            .unwrap()
            .0
            .reply_to_google_message_id
            .as_ref()
            .and_then(|id| indices.get(id))
        {
            children[*parent].push(i);
            indegree[i] += 1;
        }
    }
    let mut remaining: std::collections::BTreeSet<_> = keys.iter().cloned().collect();
    let mut ready = std::collections::BinaryHeap::new();
    for (i, key) in keys.iter().enumerate() {
        if indegree[i] == 0 {
            ready.push(std::cmp::Reverse(key.clone()));
        }
    }
    let mut ordered = Vec::with_capacity(inputs.len());
    while !remaining.is_empty() {
        let key = ready
            .pop()
            .map(|std::cmp::Reverse(key)| key)
            .unwrap_or_else(|| remaining.first().unwrap().clone());
        if !remaining.remove(&key) {
            continue;
        }
        let i = key.3;
        ordered.push(inputs[i].take().unwrap());
        for &child in &children[i] {
            indegree[child] -= 1;
            if indegree[child] == 0 && inputs[child].is_some() {
                ready.push(std::cmp::Reverse(keys[child].clone()));
            }
        }
    }
    ordered
}

/// The acquisition source of an RCS observation. Callers must select this explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsObservationProvenance {
    Live,
    Historical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcsContextExpectation {
    pub ownership_generation: u64,
    pub link_generation: u64,
    pub session_generation: u64,
    pub context_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsReceiveOutcome {
    Inserted,
    Duplicate,
    UnmatchedOutgoing,
    OutgoingMatched,
    StatusApplied,
    StatusUnchanged,
    Rejected(RcsReceiveCode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsProjectedStatus {
    Sending,
    Sent,
    Failed,
    Delivered,
    Read,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RcsConversationTransport {
    Rcs,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct RcsConversationMetadata {
    pub conversation_id: ConversationId,
    pub transport: RcsConversationTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rcs_encryption: Option<bool>,
    #[serde(default)]
    pub rcs_history_gap: bool,
    pub logical_revision: u64,
    pub writer_device_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcsMessageStatusProjection {
    pub status: RcsMessageStatus,
    pub rcs_reported: bool,
}

/// Batched message-page projection for reply targets, RCS message status/reported flags, incoming
/// RCS media slots, outgoing RCS media slot statuses, and outgoing send-cancellation views.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageRcsProjection {
    pub reply_summaries: HashMap<MessageId, MessageReplySummary>,
    pub message_status: HashMap<MessageId, Option<RcsMessageStatusProjection>>,
    pub message_reported: HashMap<MessageId, Option<bool>>,
    pub incoming_media_views: HashMap<MessageId, Vec<RcsMediaReceiveView>>,
    pub outgoing_media_statuses: HashMap<(MessageId, u32), RcsMediaOutgoingStatus>,
    pub send_cancellations: HashMap<MessageId, Option<SendCancellationView>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsStatusApplication {
    pub google_message_id: String,
    pub google_conversation_id: String,
    pub tmp_id: Option<String>,
    pub status: RcsProjectedStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsIdentityOutcome {
    Recorded,
    Duplicate,
    Rejected(RcsReceiveCode),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsCutover {
    pub owner: RcsReceiveOwner,
    pub ownership_generation: u64,
    pub freeze_detector_floor: i64,
    pub ambiguous_detector_alert: bool,
}

enum CutoverAuthority {
    Legacy,
    LinkedGateway {
        expected_ownership_generation: u64,
    },
    OwnerUnlink {
        expected_ownership_generation: u64,
        expected_lifecycle_generation: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsReceiveAlert {
    None,
    AmbiguousProviderWindow,
    DetectorOverflow,
    GatewayUnavailable,
}

impl RcsReceiveAlert {
    fn from_code(value: Option<&str>) -> Result<Self, Error> {
        match value {
            None => Ok(Self::None),
            Some("ambiguous_provider_window") => Ok(Self::AmbiguousProviderWindow),
            Some("detector_overflow") => Ok(Self::DetectorOverflow),
            Some("gateway_unavailable") => Ok(Self::GatewayUnavailable),
            Some(_) => Err(Error::Database),
        }
    }
}

/// Local-only historical catch-up state, stored under metadata `rcs_recovery:<conversation_id>`.
/// It never replicates. `watermark_ms` is the newest sort time fully traversed; the hint is advisory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsRecoveryState {
    pub watermark_ms: i64,
    pub resume_hint: Option<RcsResumeHint>,
    pub incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RcsResumeHint {
    pub target_ms: i64,
    pub cursor: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsRecoveryOutcome {
    Recorded,
    Rejected(RcsReceiveCode),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsReceiveState {
    pub owner: RcsReceiveOwner,
    pub ownership_generation: u64,
    pub detector_floor: i64,
    pub proof_time_ms: i64,
    pub observed_detector_high_water: i64,
    pub alert: RcsReceiveAlert,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsCutoverAlerts {
    pub count: u64,
    pub conversation_ids: Vec<ConversationId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcsUnlinkCutoverGenerations {
    pub ownership_generation: u64,
    pub lifecycle_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsReceiveContext {
    pub conversation_id: ConversationId,
    pub google_conversation_id: String,
    pub ownership_generation: u64,
    pub lifecycle_generation: u64,
    pub owner: RcsReceiveOwner,
    pub recovery: RcsRecoveryState,
    pub expectation: RcsContextExpectation,
}

/// One record of a 1:1 creation request, with its reply target and optional chat status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsCreateObservationInput {
    pub record: RcsProjectedRecord,
    pub reply_to_google_message_id: Option<String>,
    pub status: Option<RcsStatusApplication>,
}

/// The first history page a creation request carries, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsCreateFirstPage {
    pub records: Vec<RcsCreateObservationInput>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub newest_ms: Option<i64>,
}

/// A request to create and claim the 1:1 conversation for one Google thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsCreateAndClaimRequest {
    pub observation: crate::RcsMappingObservation,
    pub expected_lifecycle_generation: u64,
    pub expected_link_generation: u64,
    pub expected_session_generation: u64,
    pub expected_context_revision: u64,
    pub live_record: Option<RcsCreateObservationInput>,
    pub first_page: Option<RcsCreateFirstPage>,
}

/// The result of `create_and_claim_rcs_conversation`. Every variant except `Created` leaves the
/// store unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsCreateAndClaimOutcome {
    Created {
        conversation_id: ConversationId,
        ownership_generation: u64,
        proof_time_ms: i64,
        needs_more_recovery: bool,
        media_receive_needed: bool,
        outbox_enqueued: bool,
    },
    AlreadyResolved {
        conversation_id: ConversationId,
    },
    NotReady,
    NoRecentMessages,
    Refused {
        code: &'static str,
    },
}

impl Client {
    pub fn rcs_cutover_alerts(&self) -> Result<RcsCutoverAlerts, Error> {
        let store = self.lock()?;
        let conversation_ids = store
            .conn
            .prepare("SELECT conversation_id FROM rcs_lane_ownership WHERE alert_code='ambiguous_provider_window' ORDER BY conversation_id")?
            .query_map([], |row| row.get::<_, String>(0))?
            .map(|row| row?.parse().map_err(|_| Error::Database))
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(RcsCutoverAlerts {
            count: conversation_ids.len() as u64,
            conversation_ids,
        })
    }

    pub fn publish_rcs_conversation_metadata(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        rcs_encryption: Option<bool>,
    ) -> Result<bool, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            return Err(Error::InvalidRequest(
                "stale RCS conversation metadata writer",
            ));
        };
        if ownership.owner != RcsReceiveOwner::Link
            || ownership.ownership_generation != ownership_generation
        {
            return Err(Error::InvalidRequest(
                "stale RCS conversation metadata writer",
            ));
        }
        let history_gap = load_receive_state(&tx, conversation_id)?
            .map(|state| history_gap(state.alert))
            .unwrap_or(false);
        publish_metadata(&tx, &ctx, conversation_id, rcs_encryption, history_gap)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn rcs_conversation_metadata(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<RcsConversationMetadata>, Error> {
        self.lock()?
            .conn
            .prepare_cached(
                "SELECT rcs_encryption,rcs_history_gap,logical_revision,writer_device_id FROM rcs_conversation_metadata WHERE conversation_id=?",
            )?
            .query_row(
                [conversation_id.to_string()],
                |row| {
                    Ok(RcsConversationMetadata {
                        conversation_id,
                        transport: RcsConversationTransport::Rcs,
                        rcs_encryption: row.get::<_, Option<i64>>(0)?.map(|value| value != 0),
                        rcs_history_gap: row.get::<_, bool>(1)?,
                        logical_revision: u64::try_from(row.get::<_, i64>(2)?).map_err(|_| rusqlite::Error::InvalidQuery)?,
                        writer_device_id: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn rcs_message_status(
        &self,
        message_id: MessageId,
    ) -> Result<Option<RcsMessageStatusProjection>, Error> {
        self.lock()?
            .conn
            .prepare_cached(
                "SELECT status_rank,rcs_reported FROM rcs_message_status WHERE message_id=? AND status_rank>0",
            )?
            .query_row(
                [message_id.to_string()],
                |row| {
                    Ok(RcsMessageStatusProjection {
                        status: status_from_rank(row.get(0)?)?,
                        rcs_reported: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn rcs_message_reported(&self, message_id: MessageId) -> Result<Option<bool>, Error> {
        self.lock()?
            .conn
            .prepare_cached("SELECT rcs_reported FROM rcs_message_status WHERE message_id=?")?
            .query_row([message_id.to_string()], |row| row.get(0))
            .optional()
            .map_err(Into::into)
    }

    /// Pre-fetches reply summaries, RCS message status/reported flags, incoming RCS media slot
    /// views, outgoing RCS media slot statuses, and outgoing send-cancellation views for an entire
    /// message page under a single store lock.
    pub fn page_rcs_projection(
        &self,
        messages: &[&MessagePayload],
    ) -> Result<PageRcsProjection, Error> {
        if messages.is_empty() {
            return Ok(PageRcsProjection::default());
        }
        let store = self.lock()?;
        let conn = &store.conn;
        let active_epoch = store.active_epoch;
        let mut projection = PageRcsProjection::default();

        // 1. Reply summaries for distinct reply_to targets.
        let mut seen_targets = HashSet::new();
        let targets: Vec<MessageId> = messages
            .iter()
            .filter_map(|message| message.reply_to)
            .filter(|target| seen_targets.insert(*target))
            .collect();
        if !targets.is_empty() {
            let target_ids: Vec<String> = targets.iter().map(ToString::to_string).collect();
            let targets_json = serde_json::to_string(&target_ids).map_err(|_| Error::Database)?;
            let mut stmt = conn.prepare_cached(
                "SELECT m.id,m.payload FROM messages m
                 WHERE m.id IN (SELECT value FROM json_each(?1))
                   AND NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id=m.id AND x.state='confirmed')
                   AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id)",
            )?;
            let rows = stmt
                .query_map([&targets_json], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut stored_targets: HashMap<MessageId, MessagePayload> =
                HashMap::with_capacity(rows.len());
            for (id_str, payload_str) in rows {
                let target_id: MessageId = crate::parse(&id_str)?;
                stored_targets.insert(target_id, decode(payload_str.as_bytes())?);
            }
            for target in targets {
                let summary = match stored_targets.get(&target) {
                    Some(payload) => MessageReplySummary {
                        message_id: target,
                        sender_self: payload.direction == Direction::Outgoing,
                        sender_address: payload.sender_address.clone(),
                        excerpt: Some(quote_excerpt(&payload.body))
                            .filter(|excerpt| !excerpt.is_empty()),
                        available: true,
                    },
                    None => MessageReplySummary {
                        message_id: target,
                        sender_self: false,
                        sender_address: None,
                        excerpt: None,
                        available: false,
                    },
                };
                projection.reply_summaries.insert(target, summary);
            }
        }

        // Partition page messages by the subsets each RCS/cancellation table applies to.
        let mut status_ids = Vec::new();
        let mut seen_status = HashSet::new();
        let mut incoming_rcs_ids = Vec::new();
        let mut seen_incoming_rcs = HashSet::new();
        let mut outgoing_media_ids = Vec::new();
        let mut seen_outgoing_media = HashSet::new();
        let mut outgoing_ids = Vec::new();
        let mut seen_outgoing = HashSet::new();

        for message in messages {
            let id = message.record.message_id;
            let is_rcs = message.transport == Transport::Rcs;
            let is_outgoing = message.direction == Direction::Outgoing;
            if (is_rcs || is_outgoing) && seen_status.insert(id) {
                status_ids.push(id);
                projection.message_status.insert(id, None);
                projection.message_reported.insert(id, None);
            }
            if is_rcs && message.direction == Direction::Incoming && seen_incoming_rcs.insert(id) {
                incoming_rcs_ids.push(id);
            }
            if is_outgoing
                && !message.record.attachments.is_empty()
                && seen_outgoing_media.insert(id)
            {
                outgoing_media_ids.push(id);
            }
            if is_outgoing && seen_outgoing.insert(id) {
                outgoing_ids.push(id);
            }
        }

        // 2. Batched rcs_message_status + rcs_reported in 1 json_each query.
        if !status_ids.is_empty() {
            let ids: Vec<String> = status_ids.iter().map(ToString::to_string).collect();
            let ids_json = serde_json::to_string(&ids).map_err(|_| Error::Database)?;
            let mut stmt = conn.prepare_cached(
                "SELECT message_id,status_rank,rcs_reported FROM rcs_message_status WHERE message_id IN (SELECT value FROM json_each(?1))",
            )?;
            let rows = stmt.query_map([&ids_json], |row| {
                let id_str: String = row.get(0)?;
                let rank: i64 = row.get(1)?;
                let reported: bool = row.get(2)?;
                let status = if rank > 0 {
                    Some(status_from_rank(rank)?)
                } else {
                    None
                };
                Ok((id_str, status, reported))
            })?;
            for row in rows {
                let (id_str, status, reported) = row?;
                let id: MessageId = crate::parse(&id_str)?;
                projection.message_reported.insert(id, Some(reported));
                if let Some(status) = status {
                    projection.message_status.insert(
                        id,
                        Some(RcsMessageStatusProjection {
                            status,
                            rcs_reported: reported,
                        }),
                    );
                }
            }
        }

        // 3. Batched incoming RCS media slot views in 1 json_each query.
        if !incoming_rcs_ids.is_empty() {
            projection.incoming_media_views =
                rcs_media::receive_views_batch(conn, &incoming_rcs_ids)?;
        }

        // 4. Batched outgoing RCS media slot statuses in 1 json_each query.
        if !outgoing_media_ids.is_empty() {
            let ids: Vec<String> = outgoing_media_ids.iter().map(ToString::to_string).collect();
            let ids_json = serde_json::to_string(&ids).map_err(|_| Error::Database)?;
            let mut stmt = conn.prepare_cached(
                "SELECT message_id,attachment_index,state,reason FROM rcs_media_send_status WHERE message_id IN (SELECT value FROM json_each(?1))",
            )?;
            let rows = stmt
                .query_map([&ids_json], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut page_messages = HashMap::new();
            for message in messages {
                if message.direction == Direction::Outgoing
                    && !message.record.attachments.is_empty()
                {
                    page_messages
                        .entry(message.record.message_id)
                        .or_insert(*message);
                }
            }
            for (id_str, index_i64, state_str, reason_str) in rows {
                let id: MessageId = crate::parse(&id_str)?;
                let attachment_index = u32::try_from(index_i64).map_err(|_| Error::Database)?;
                let attachment_id = page_messages
                    .get(&id)
                    .ok_or(Error::NotFound)?
                    .record
                    .attachments
                    .get(attachment_index as usize)
                    .ok_or(Error::NotFound)?
                    .attachment_id;
                let status = RcsMediaOutgoingStatus {
                    message_id: id,
                    attachment_index,
                    attachment_id,
                    state: RcsMediaSyncState::from_code(&state_str).ok_or(Error::Database)?,
                    reason: reason_str
                        .map(|value| {
                            RcsMediaNotSentReason::from_code(&value).ok_or(Error::Database)
                        })
                        .transpose()?,
                };
                projection
                    .outgoing_media_statuses
                    .insert((id, attachment_index), status);
            }
        }

        // 5. Batched send-cancellation views for outgoing messages on the page.
        if !outgoing_ids.is_empty() {
            let ids: Vec<String> = outgoing_ids.iter().map(ToString::to_string).collect();
            let ids_json = serde_json::to_string(&ids).map_err(|_| Error::Database)?;
            let mut any_epoch_cap: HashMap<String, Option<bool>> = HashMap::new();
            let mut active_epoch_cap: HashMap<String, Option<bool>> = HashMap::new();

            let mut existing_rows: HashMap<MessageId, (String, String)> = HashMap::new();
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT message_id,state,target_gateway_id FROM send_cancellations WHERE message_id IN (SELECT value FROM json_each(?1))",
                )?;
                let rows = stmt.query_map([&ids_json], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let (id_str, state, target) = row?;
                    existing_rows.insert(crate::parse(&id_str)?, (state, target));
                }
            }

            let mut first_commands: HashMap<MessageId, (String, String)> = HashMap::new();
            if active_epoch.is_some() && existing_rows.len() < outgoing_ids.len() {
                let mut stmt = conn.prepare_cached(
                    "SELECT message_id,command_id,gateway_device_id FROM commands WHERE message_id IN (SELECT value FROM json_each(?1))",
                )?;
                let rows = stmt.query_map([&ids_json], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let (id_str, cmd_id, gw_id) = row?;
                    let id: MessageId = crate::parse(&id_str)?;
                    let replace = match first_commands.get(&id) {
                        None => true,
                        Some((best_cmd, _)) => cmd_id < *best_cmd,
                    };
                    if replace {
                        first_commands.insert(id, (cmd_id, gw_id));
                    }
                }
            }

            let command_ids: Vec<String> = first_commands
                .iter()
                .filter(|(id, _)| !existing_rows.contains_key(*id))
                .map(|(_, (command, _))| {
                    let command: CommandId = crate::parse(command)?;
                    Ok(command.to_string())
                })
                .collect::<Result<_, Error>>()?;
            let mut submitted = HashSet::new();
            if !command_ids.is_empty() {
                let command_ids_json =
                    serde_json::to_string(&command_ids).map_err(|_| Error::Database)?;
                {
                    let mut stmt = conn.prepare_cached(
                        "SELECT command_id,state FROM attempts WHERE command_id IN (SELECT value FROM json_each(?1))",
                    )?;
                    let rows = stmt.query_map([&command_ids_json], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?;
                    for row in rows {
                        let (command, state) = row?;
                        if matches!(
                            crate::decode_state(&state)?,
                            crate::SendState::SubmittedToOs
                                | crate::SendState::Sent
                                | crate::SendState::Delivered
                        ) {
                            submitted.insert(command);
                        }
                    }
                }
                for sql in [
                    "SELECT s.command_id FROM send_status s JOIN commands c ON c.command_id=s.command_id WHERE s.command_id IN (SELECT value FROM json_each(?1)) AND s.producer_device_id=c.gateway_device_id AND s.state IN ('submitted_to_os','sent','delivered')",
                    "SELECT command_id FROM rcs_media_send_ledger WHERE command_id IN (SELECT value FROM json_each(?1)) AND state IN ('submitted','accepted')",
                ] {
                    let mut stmt = conn.prepare_cached(sql)?;
                    let rows =
                        stmt.query_map([&command_ids_json], |row| row.get::<_, String>(0))?;
                    for row in rows {
                        submitted.insert(row?);
                    }
                }
            }

            for id in outgoing_ids {
                if let Some((state_str, target)) = existing_rows.get(&id) {
                    let state = crate::cancellation_state(state_str)?;
                    let supported = match any_epoch_cap.get(target) {
                        Some(&cached) => cached,
                        None => {
                            let queried: Option<bool> = conn
                                .prepare_cached(
                                    "SELECT supported FROM send_cancellation_capabilities WHERE device_id=?",
                                )?
                                .query_row([target], |row| row.get(0))
                                .optional()?;
                            any_epoch_cap.insert(target.clone(), queried);
                            queried
                        }
                    };
                    projection.send_cancellations.insert(
                        id,
                        Some(SendCancellationView {
                            state,
                            can_request: false,
                            requires_gateway_update: supported != Some(true),
                        }),
                    );
                    continue;
                }

                let Some(epoch) = active_epoch else {
                    projection.send_cancellations.insert(
                        id,
                        Some(SendCancellationView {
                            state: SendCancellationState::None,
                            can_request: false,
                            requires_gateway_update: false,
                        }),
                    );
                    continue;
                };

                let target = first_commands.get(&id);
                let eligible = target
                    .map(|(command, _)| {
                        let command: CommandId = crate::parse(command)?;
                        Ok::<_, Error>(!submitted.contains(&command.to_string()))
                    })
                    .transpose()?
                    .unwrap_or(false);
                let supported = match target {
                    Some((_, gw)) => match active_epoch_cap.get(gw) {
                        Some(&cached) => cached,
                        None => {
                            let queried: Option<bool> = conn
                                .prepare_cached(
                                    "SELECT supported FROM send_cancellation_capabilities WHERE device_id=? AND key_epoch=?",
                                )?
                                .query_row(params![gw, epoch], |row| row.get(0))
                                .optional()?;
                            active_epoch_cap.insert(gw.clone(), queried);
                            queried
                        }
                    },
                    None => None,
                };
                projection.send_cancellations.insert(
                    id,
                    Some(SendCancellationView {
                        state: SendCancellationState::None,
                        can_request: eligible && supported == Some(true),
                        requires_gateway_update: eligible
                            && target.is_some()
                            && supported != Some(true),
                    }),
                );
            }
        }

        Ok(projection)
    }

    /// Records proof-time link ownership without importing pre-proof provider history.
    pub fn begin_rcs_link_ownership(
        &self,
        conversation_id: ConversationId,
        provider_floor: i64,
    ) -> Result<RcsOwnership, Error> {
        if provider_floor < 0 {
            return Err(Error::InvalidRequest("invalid RCS ownership checkpoint"));
        }
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let generation = next_generation(&tx, conversation_id)?;
        let proof_time_ms =
            crate::notifications::now_ms().saturating_sub(RCS_CLAIM_BACKFILL_WINDOW_MS);
        write_link_generation(
            &tx,
            conversation_id,
            generation,
            provider_floor,
            proof_time_ms,
        )?;
        let owner_google = crate::rcs_mapping::get(&tx, conversation_id)?
            .map(|mapping| mapping.google_conversation_id);
        write_link_owner_google(&tx, conversation_id, owner_google.as_deref())?;
        publish_metadata(&tx, &ctx, conversation_id, None, false)?;
        tx.commit()?;
        Ok(RcsOwnership {
            conversation_id,
            owner: RcsReceiveOwner::Link,
            ownership_generation: generation as u64,
            detector_floor: provider_floor,
            proof_time_ms,
            observed_detector_high_water: provider_floor,
        })
    }

    /// Claims the link receive lane only when the current exact mapping proof and link lifecycle
    /// are still fenced by the caller's observation generations.
    pub fn claim_rcs_link_ownership(
        &self,
        claim: RcsLinkOwnershipClaim,
    ) -> Result<RcsLinkOwnershipClaimOutcome, Error> {
        if claim.provider_floor < 0 {
            return Err(Error::InvalidRequest("invalid RCS ownership checkpoint"));
        }
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mapping = match crate::rcs_mapping::get(&tx, claim.conversation_id)? {
            Some(mapping) if crate::rcs_mapping::receive_guarded(&tx, &mapping)? => mapping,
            _ => {
                tx.commit()?;
                return Ok(RcsLinkOwnershipClaimOutcome::Refused);
            }
        };
        let Some(lifecycle) = crate::rcs_mapping::recorded_link_lifecycle_metadata(&tx)? else {
            tx.commit()?;
            return Ok(RcsLinkOwnershipClaimOutcome::Refused);
        };
        let proof_is_current = mapping.google_conversation_id == claim.google_conversation_id
            && mapping.mapping_revision == claim.mapping_revision
            && lifecycle.state == crate::RcsCapabilityState::Linked
            && lifecycle.generation == claim.expected_lifecycle_generation
            && crate::rcs_mapping::context_is_current(
                &tx,
                claim.expected_link_generation,
                claim.expected_session_generation,
                claim.expected_context_revision,
                true,
            )?;
        if !proof_is_current {
            tx.commit()?;
            return Ok(RcsLinkOwnershipClaimOutcome::Refused);
        }
        let stored_owner_google = read_link_owner_google(&tx, claim.conversation_id)?;
        if let Some(existing) = load_ownership(&tx, claim.conversation_id)?
            && existing.owner == RcsReceiveOwner::Link
            && stored_owner_google.as_deref() == Some(claim.google_conversation_id.as_str())
        {
            tx.commit()?;
            return Ok(RcsLinkOwnershipClaimOutcome::Claimed(existing));
        }
        let proof_time_ms =
            crate::notifications::now_ms().saturating_sub(RCS_CLAIM_BACKFILL_WINDOW_MS);
        let generation = next_generation(&tx, claim.conversation_id)?;
        write_link_generation(
            &tx,
            claim.conversation_id,
            generation,
            claim.provider_floor,
            proof_time_ms,
        )?;
        write_link_owner_google(
            &tx,
            claim.conversation_id,
            Some(&claim.google_conversation_id),
        )?;
        publish_metadata(&tx, &ctx, claim.conversation_id, None, false)?;
        tx.commit()?;
        Ok(RcsLinkOwnershipClaimOutcome::Claimed(RcsOwnership {
            conversation_id: claim.conversation_id,
            owner: RcsReceiveOwner::Link,
            ownership_generation: generation as u64,
            detector_floor: claim.provider_floor,
            proof_time_ms,
            observed_detector_high_water: claim.provider_floor,
        }))
    }

    /// Persists immutable link identity before R2 associates it with a vault message.
    pub fn record_rcs_link_identity(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        google_message_id: &str,
        google_conversation_id: &str,
    ) -> Result<RcsIdentityOutcome, Error> {
        if google_message_id.is_empty() || google_conversation_id.is_empty() {
            return Ok(RcsIdentityOutcome::Rejected(
                RcsReceiveCode::IdentityConflict,
            ));
        }
        let mut store = self.lock()?;
        let (conn, _) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            return Ok(RcsIdentityOutcome::Rejected(
                RcsReceiveCode::ConversationUnproven,
            ));
        };
        if ownership.owner != RcsReceiveOwner::Link
            || ownership.ownership_generation != ownership_generation
        {
            return Ok(RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale));
        }
        let outcome = record_identity(
            &tx,
            conversation_id,
            ownership_generation,
            google_message_id,
            google_conversation_id,
            None,
            false,
        )?;
        if let RcsIdentityOutcome::Rejected(_) = outcome {
            return Ok(outcome);
        }
        tx.commit()?;
        Ok(outcome)
    }

    pub fn ingest_rcs_projected_record(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        record: RcsProjectedRecord,
    ) -> Result<RcsReceiveOutcome, Error> {
        self.ingest_rcs_receive_observation(
            conversation_id,
            ownership_generation,
            record,
            None,
            RcsObservationProvenance::Live,
        )
    }

    pub fn ingest_rcs_projected_observation(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        record: RcsProjectedRecord,
        provenance: RcsObservationProvenance,
    ) -> Result<RcsReceiveOutcome, Error> {
        self.ingest_rcs_receive_observation(
            conversation_id,
            ownership_generation,
            record,
            None,
            provenance,
        )
    }

    /// Ingests one observation. `sender` is required for group conversations and must be absent
    /// for 1:1 conversations.
    pub fn ingest_rcs_receive_observation(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        record: RcsProjectedRecord,
        sender: Option<RcsGroupSender>,
        provenance: RcsObservationProvenance,
    ) -> Result<RcsReceiveOutcome, Error> {
        self.ingest_rcs_receive_observation_replying(
            conversation_id,
            ownership_generation,
            record,
            sender,
            provenance,
            None,
        )
    }

    /// As `ingest_rcs_receive_observation`, with the Google id of the message this record replies
    /// to. An invalid id is treated as absent. The reply target is stored on a new message only,
    /// never on a duplicate or an already stored message. A target that is not resolved in the
    /// conversation's merge survivor leaves `reply_to` unset and increments the unresolved count
    /// (diagnostic 339).
    pub fn ingest_rcs_receive_observation_replying(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        record: RcsProjectedRecord,
        sender: Option<RcsGroupSender>,
        provenance: RcsObservationProvenance,
        reply_to_google_message_id: Option<&str>,
    ) -> Result<RcsReceiveOutcome, Error> {
        self.ingest_rcs_receive_observation_replying_with_progress(
            conversation_id,
            ownership_generation,
            record,
            sender,
            provenance,
            reply_to_google_message_id,
        )
        .map(|(outcome, _)| outcome)
    }

    /// As `ingest_rcs_receive_observation_replying`, and reports whether the ingest enqueued an
    /// outbox envelope in the same committed transaction.
    pub fn ingest_rcs_receive_observation_replying_with_progress(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        record: RcsProjectedRecord,
        sender: Option<RcsGroupSender>,
        provenance: RcsObservationProvenance,
        reply_to_google_message_id: Option<&str>,
    ) -> Result<(RcsReceiveOutcome, bool), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outbox_before = outbox_max_rowid(&tx)?;
        let (outcome, should_commit) = ingest_observation_in_tx(
            &tx,
            &ctx,
            conversation_id,
            ownership_generation,
            record,
            sender,
            provenance,
            reply_to_google_message_id,
        )?;
        if !should_commit {
            return Ok((outcome, false));
        }
        let outbox_enqueued = outbox_max_rowid(&tx)? > outbox_before;
        tx.commit()?;
        Ok((outcome, outbox_enqueued))
    }

    pub fn apply_rcs_projected_status(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        application: RcsStatusApplication,
    ) -> Result<RcsReceiveOutcome, Error> {
        self.apply_rcs_projected_status_with_progress(
            conversation_id,
            ownership_generation,
            application,
        )
        .map(|(outcome, _)| outcome)
    }

    /// As `apply_rcs_projected_status`, and reports whether the status enqueued an outbox envelope
    /// in the same committed transaction.
    pub fn apply_rcs_projected_status_with_progress(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        application: RcsStatusApplication,
    ) -> Result<(RcsReceiveOutcome, bool), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outbox_before = outbox_max_rowid(&tx)?;
        let (outcome, should_commit) = apply_projected_status_in_tx(
            &tx,
            &ctx,
            conversation_id,
            ownership_generation,
            application,
        )?;
        if !should_commit {
            return Ok((outcome, false));
        }
        let outbox_enqueued = outbox_max_rowid(&tx)? > outbox_before;
        tx.commit()?;
        Ok((outcome, outbox_enqueued))
    }

    /// Creates and claims the 1:1 conversation for a Google thread that has no Peppy conversation
    /// yet. One immediate transaction holds every write, so a refusal or an empty result leaves
    /// the store untouched.
    pub fn create_and_claim_rcs_conversation(
        &self,
        request: RcsCreateAndClaimRequest,
        now_ms: i64,
    ) -> Result<RcsCreateAndClaimOutcome, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !crate::rcs_mapping::one_to_one_creation_ready_in_tx(&tx, ctx.keys)? {
            return Ok(RcsCreateAndClaimOutcome::NotReady);
        }
        let Some(floor_ms) =
            crate::rcs_mapping::one_to_one_creation_floor_ms(&tx, ctx.device_id, now_ms)?
        else {
            return Ok(RcsCreateAndClaimOutcome::Refused {
                code: "link_unavailable",
            });
        };
        let RcsCreateAndClaimRequest {
            observation,
            expected_lifecycle_generation,
            expected_link_generation,
            expected_session_generation,
            expected_context_revision,
            live_record,
            first_page,
        } = request;
        let google_conversation_id = observation.google_conversation_id.as_str();
        let is_recent = |input: &RcsCreateObservationInput| {
            input.record.google_conversation_id == google_conversation_id
                && input.record.sent_at_ms.is_some_and(|ts| ts > floor_ms)
        };
        let live_input = live_record.filter(|input| is_recent(input));
        let live_max = live_input
            .as_ref()
            .and_then(|input| input.record.sent_at_ms);
        let (recovery, needs_more_recovery) =
            created_recovery_state(first_page.as_ref(), live_max, floor_ms);
        let page_inputs: Vec<RcsCreateObservationInput> = first_page
            .map(|page| page.records)
            .unwrap_or_default()
            .into_iter()
            .filter(|input| is_recent(input))
            .collect();
        if live_input.is_none() && page_inputs.is_empty() {
            return Ok(RcsCreateAndClaimOutcome::NoRecentMessages);
        }
        let outbox_before = outbox_max_rowid(&tx)?;
        let lifecycle_matches = crate::rcs_mapping::recorded_link_lifecycle_metadata(&tx)?
            .is_some_and(|lifecycle| {
                lifecycle.state == crate::rcs_capability::RcsCapabilityState::Linked
                    && lifecycle.generation == expected_lifecycle_generation
            });
        if !lifecycle_matches {
            return Ok(RcsCreateAndClaimOutcome::Refused {
                code: "link_unavailable",
            });
        }
        if (
            observation.link_generation,
            observation.session_generation,
            observation.context_revision,
        ) != (
            expected_link_generation,
            expected_session_generation,
            expected_context_revision,
        ) {
            return Ok(RcsCreateAndClaimOutcome::Refused {
                code: "retired_context",
            });
        }
        if !unique_current_gateway(&tx, ctx.device_id)? {
            return Ok(RcsCreateAndClaimOutcome::Refused {
                code: "gateway_unavailable",
            });
        }
        let mapping = match crate::rcs_mapping::verify_and_store_created_one_to_one(
            &tx,
            &observation,
            now_ms,
        )? {
            Ok(mapping) => mapping,
            Err(crate::rcs_mapping::CreatedMappingStop::AlreadyResolved(conversation_id)) => {
                return Ok(RcsCreateAndClaimOutcome::AlreadyResolved { conversation_id });
            }
            Err(crate::rcs_mapping::CreatedMappingStop::Refused(refusal)) => {
                return Ok(RcsCreateAndClaimOutcome::Refused {
                    code: refusal.code(),
                });
            }
        };
        if !crate::rcs_mapping::context_is_current(
            &tx,
            expected_link_generation,
            expected_session_generation,
            expected_context_revision,
            true,
        )? {
            return Ok(RcsCreateAndClaimOutcome::Refused {
                code: "retired_context",
            });
        }
        let conversation_id = mapping.conversation_id;
        write_link_generation(&tx, conversation_id, 1, 0, floor_ms)?;
        write_link_owner_google(
            &tx,
            conversation_id,
            Some(mapping.google_conversation_id.as_str()),
        )?;
        publish_metadata(&tx, &ctx, conversation_id, None, false)?;

        let mut media_receive_needed = false;
        let inputs = ordered_create_inputs(page_inputs, live_input, now_ms);
        for (input, provenance) in inputs {
            let RcsCreateObservationInput {
                record,
                reply_to_google_message_id,
                status,
            } = input;
            let has_attachments = !record.attachments.is_empty();
            let (outcome, should_commit) = ingest_observation_in_tx(
                &tx,
                &ctx,
                conversation_id,
                1,
                record,
                None,
                provenance,
                reply_to_google_message_id.as_deref(),
            )?;
            match outcome {
                RcsReceiveOutcome::Rejected(RcsReceiveCode::ProviderFloor) => continue,
                RcsReceiveOutcome::Rejected(_) => {
                    return Ok(RcsCreateAndClaimOutcome::Refused {
                        code: "ingest_rejected",
                    });
                }
                _ if !should_commit => {
                    return Ok(RcsCreateAndClaimOutcome::Refused {
                        code: "ingest_rejected",
                    });
                }
                _ => {}
            }
            media_receive_needed |= has_attachments;
            if let Some(status) = status {
                let (status_outcome, _) =
                    apply_projected_status_in_tx(&tx, &ctx, conversation_id, 1, status)?;
                if matches!(
                    status_outcome,
                    RcsReceiveOutcome::Rejected(code) if code != RcsReceiveCode::ProviderFloor
                ) {
                    return Ok(RcsCreateAndClaimOutcome::Refused {
                        code: "ingest_rejected",
                    });
                }
            }
        }
        write_recovery_state(&tx, conversation_id, Some(&recovery))?;

        let has_message: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id=?1)",
            [conversation_id.to_string()],
            |row| row.get(0),
        )?;
        if !has_message {
            return Ok(RcsCreateAndClaimOutcome::NoRecentMessages);
        }
        let outbox_enqueued = outbox_max_rowid(&tx)? > outbox_before;
        tx.commit()?;
        Ok(RcsCreateAndClaimOutcome::Created {
            conversation_id,
            ownership_generation: 1,
            proof_time_ms: floor_ms,
            needs_more_recovery,
            media_receive_needed,
            outbox_enqueued,
        })
    }

    /// Records a fenced resume hint after a page's ingests. The hint is advisory; the watermark is
    /// untouched and the gap stays open until `complete_rcs_recovery`.
    pub fn record_rcs_recovery_progress(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        target_ms: i64,
        cursor: &str,
    ) -> Result<RcsRecoveryOutcome, Error> {
        if !valid_token(cursor) {
            return Ok(RcsRecoveryOutcome::Rejected(RcsReceiveCode::CursorInvalid));
        }
        self.update_rcs_recovery(conversation_id, ownership_generation, |state| {
            state.resume_hint = Some(RcsResumeHint {
                target_ms,
                cursor: cursor.into(),
            });
            state.incomplete = true;
        })
    }

    /// Advances the watermark to a fully traversed target (never backwards) and clears the gap.
    pub fn complete_rcs_recovery(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        target_ms: i64,
    ) -> Result<RcsRecoveryOutcome, Error> {
        self.update_rcs_recovery(conversation_id, ownership_generation, |state| {
            state.watermark_ms = state.watermark_ms.max(target_ms);
            state.resume_hint = None;
            state.incomplete = false;
        })
    }

    /// Drops a resume hint whose cursor failed. The gap stays open so a later trigger restarts.
    pub fn clear_rcs_recovery_hint(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
    ) -> Result<RcsRecoveryOutcome, Error> {
        self.update_rcs_recovery(conversation_id, ownership_generation, |state| {
            state.resume_hint = None;
            state.incomplete = true;
        })
    }

    fn update_rcs_recovery(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        update: impl FnOnce(&mut RcsRecoveryState),
    ) -> Result<RcsRecoveryOutcome, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            return Ok(RcsRecoveryOutcome::Rejected(
                RcsReceiveCode::ConversationUnproven,
            ));
        };
        if ownership.owner != RcsReceiveOwner::Link
            || ownership.ownership_generation != ownership_generation
        {
            return Ok(RcsRecoveryOutcome::Rejected(RcsReceiveCode::OwnershipStale));
        }
        if !unique_current_gateway(&tx, ctx.device_id)? {
            return Ok(RcsRecoveryOutcome::Rejected(
                RcsReceiveCode::GatewayUnavailable,
            ));
        }
        if group_receive_closed(&tx, conversation_id)?
            || one_to_one_receive_closed(&tx, conversation_id, None)?
        {
            return Ok(RcsRecoveryOutcome::Rejected(
                RcsReceiveCode::ConversationUnproven,
            ));
        }
        let mut state = recovery_state_or_proof_floor(&tx, conversation_id)?;
        update(&mut state);
        write_recovery_state(&tx, conversation_id, Some(&state))?;
        tx.commit()?;
        Ok(RcsRecoveryOutcome::Recorded)
    }

    pub fn rcs_receive_state(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<RcsReceiveState>, Error> {
        load_receive_state(&self.lock()?.conn, conversation_id)
    }

    pub fn rcs_unlink_cutover_generations(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<RcsUnlinkCutoverGenerations>, Error> {
        let store = self.lock()?;
        let Some(ownership) = load_ownership(&store.conn, conversation_id)? else {
            return Ok(None);
        };
        let Some(lifecycle) = crate::rcs_mapping::recorded_link_lifecycle_metadata(&store.conn)?
        else {
            return Ok(None);
        };
        Ok(Some(RcsUnlinkCutoverGenerations {
            ownership_generation: ownership.ownership_generation,
            lifecycle_generation: lifecycle.generation,
        }))
    }

    pub fn rcs_receive_context(
        &self,
        google_conversation_id: &str,
    ) -> Result<Option<RcsReceiveContext>, Error> {
        let mut store = self.lock()?;
        let device_id = store.config.device_id;
        receive_context_in_transaction(&mut store.conn, device_id, google_conversation_id)
    }

    pub fn rcs_link_owned_conversations(&self) -> Result<Vec<RcsReceiveContext>, Error> {
        let mut store = self.lock()?;
        let device_id = store.config.device_id;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)?;
        if !unique_current_gateway(&tx, device_id)? {
            return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
        }
        let Some(lifecycle) = crate::rcs_mapping::recorded_link_lifecycle_metadata(&tx)? else {
            return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
        };
        if lifecycle.state != crate::RcsCapabilityState::Linked {
            return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
        }
        let rows = {
            let mut statement = tx.prepare(LINK_OWNED_LANES)?;
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        if rows.is_empty() {
            tx.commit()?;
            return Ok(Vec::new());
        }
        let context_tuple = current_context_tuple(&tx)?
            .ok_or(Error::InvalidRequest("local RCS context is unavailable"))?;
        let contexts = rows
            .into_iter()
            .map(
                |(conversation_id, google_conversation_id, ownership_generation)| {
                    let conversation_id: ConversationId =
                        conversation_id.parse().map_err(|_| Error::Database)?;
                    let ownership_generation = ownership_generation as u64;
                    Ok(RcsReceiveContext {
                        conversation_id,
                        google_conversation_id,
                        ownership_generation,
                        lifecycle_generation: lifecycle.generation,
                        owner: RcsReceiveOwner::Link,
                        recovery: recovery_state_or_proof_floor(&tx, conversation_id)?,
                        expectation: context_tuple.with_ownership(ownership_generation),
                    })
                },
            )
            .collect::<Result<Vec<_>, Error>>()?;
        tx.commit()?;
        Ok(contexts)
    }

    /// Enumerates terminal Link-owned lanes only after the current explicit unlink completed.
    pub fn rcs_owner_unlink_cutover_candidates(
        &self,
    ) -> Result<Vec<RcsOwnerUnlinkCutoverCandidate>, Error> {
        let mut store = self.lock()?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)?;
        let lifecycle = crate::rcs_mapping::recorded_link_lifecycle_metadata(&tx)?
            .ok_or(Error::InvalidRequest("terminal RCS unlink is unavailable"))?;
        if lifecycle.state != crate::RcsCapabilityState::Unlinked
            || !crate::rcs_send::intentional_unlink_is_current(&tx)?
        {
            return Err(Error::InvalidRequest("terminal RCS unlink is unavailable"));
        }
        let candidates = {
            let mut statement = tx.prepare(
                "SELECT conversation_id,ownership_generation FROM rcs_lane_ownership WHERE owner='link' ORDER BY conversation_id LIMIT 100",
            )?;
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
                })?
                .map(|row| {
                    let (conversation_id, ownership_generation) = row?;
                    Ok(RcsOwnerUnlinkCutoverCandidate {
                        conversation_id: conversation_id.parse().map_err(|_| Error::Database)?,
                        ownership_generation,
                        lifecycle_generation: lifecycle.generation,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?
        };
        tx.commit()?;
        Ok(candidates)
    }

    /// Routes a provider row without creating message, acquisition, or conversation state.
    pub fn route_rcs_provider_row(
        &self,
        row: RcsProviderRow,
    ) -> Result<RcsProviderRowRoute, Error> {
        self.route_rcs_provider_row_result(row)
            .map(|result| result.route)
    }

    pub fn route_rcs_provider_row_result(
        &self,
        row: RcsProviderRow,
    ) -> Result<RcsProviderRowRouteResult, Error> {
        self.route_rcs_provider_row_result_at(row, crate::notifications::now_ms)
    }

    pub(crate) fn route_rcs_provider_row_result_at(
        &self,
        row: RcsProviderRow,
        now_ms: impl FnOnce() -> i64,
    ) -> Result<RcsProviderRowRouteResult, Error> {
        validate_provider_row(&row)?;
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !local_gateway(&tx, ctx.device_id)? {
            return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
        }
        if !row.restricted {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::NotRestrictedText));
        }
        // A row belongs to a link conversation by its numbers alone: the one-to-one chat proven
        // for its other party, or the group whose roster it names. Stored message history does
        // not decide this, since rows captured before the link owned the lane name the same
        // party and would make every later row look uncertain.
        let mut conversations = BTreeSet::new();
        // Group rows match a receivable group whose roster equals the row's non-own addresses.
        let region = crate::rcs_target::resolved_region(&tx).ok().flatten();
        // Own numbers match only as exact valid E.164 values: a digit-suffix match could strip a
        // foreign participant that shares national digits with a SIM number.
        let group_own = tx
            .prepare("SELECT DISTINCT address FROM mms_own_addresses")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|own| crate::conversation_match::canonical_address(&own, region.as_deref()))
            .filter(|own| {
                own.starts_with('+')
                    && phonenumber::parse(None, own).is_ok_and(|number| number.is_valid())
            })
            .collect::<BTreeSet<_>>();
        let mut group_participants = BTreeSet::new();
        for address in row
            .addresses
            .iter()
            .filter(|address| !address.trim().is_empty())
        {
            let canon = crate::conversation_match::canonical_address(address, region.as_deref());
            if !canon.starts_with('+')
                || !phonenumber::parse(None, &canon).is_ok_and(|number| number.is_valid())
            {
                group_participants.clear();
                break;
            }
            if !group_own.contains(&canon) {
                group_participants.insert(canon);
            }
        }
        if !group_participants.is_empty() {
            conversations.extend(crate::rcs_group::receivable_conversations_for_roster(
                &tx,
                &group_participants,
            )?);
        }
        let (active, invalidated) = matched_one_to_one_proof_conversations(&tx, &row.addresses)?;
        if !active.is_empty() {
            conversations.extend(active);
        } else if conversations.is_empty() {
            conversations.extend(invalidated);
        }
        // Only a proven chat or roster may hand a row to the link. Without one, a row that names
        // a single number is still placed through the number index, so an unlinked thread is
        // told apart from a row that cannot be placed; such a row is never withheld.
        let proven_by_numbers = !conversations.is_empty();
        if let ([address], false) = (row.addresses.as_slice(), proven_by_numbers)
            && let Some(identity) = crate::rcs_mapping::canonical_recipient(address)
            && let Some(indexed) = crate::rcs_mapping::indexed_conversation(&tx, &identity)?
        {
            conversations.insert(indexed);
        }
        if conversations.len() > 1 {
            tx.commit()?;
            return Ok(RcsProviderRowRouteResult {
                route: RcsProviderRowRoute::Alert,
                reason: None,
            });
        }
        let Some(conversation_id) = conversations.pop_first() else {
            let has_link_lane: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_lane_ownership WHERE owner='link')",
                [],
                |record| record.get(0),
            )?;
            tx.commit()?;
            return Ok(if has_link_lane {
                RcsProviderRowRouteResult {
                    route: RcsProviderRowRoute::Alert,
                    reason: None,
                }
            } else {
                provider_route(RcsProviderRouteReason::NotLinkOwned)
            });
        };
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::NotLinkOwned));
        };
        if ownership.owner != RcsReceiveOwner::Link {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::NotLinkOwned));
        }
        let linked_google = match crate::rcs_mapping::get(&tx, conversation_id)? {
            // A send-only proof does not make the link the receiver: the provider keeps the row.
            Some(mapping) => crate::rcs_mapping::receive_guarded(&tx, &mapping)?
                .then_some(mapping.google_conversation_id),
            None => crate::rcs_group::receivable_mapping(&tx, conversation_id)?
                .map(|mapping| mapping.google_conversation_id),
        };
        let owner_google = read_link_owner_google(&tx, conversation_id)?;
        if linked_google.is_none() || owner_google != linked_google {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::NotLinkOwned));
        }
        if !proven_by_numbers {
            tx.commit()?;
            return Ok(RcsProviderRowRouteResult {
                route: RcsProviderRowRoute::Alert,
                reason: None,
            });
        }
        if row.observed_at_ms <= ownership.proof_time_ms {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::PreProof));
        }
        if row.observed_at_ms <= ownership.proof_time_ms + RCS_PROVIDER_GUARD_BAND_MS {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::GuardBand));
        }
        // The link owning the chat does not prove it delivered this message. The row is left
        // alone only once the link has stored, in this conversation, the text its Google message
        // id names, or its separately verified caption. A row with a picture is always captured.
        if !row.text_only {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::Media));
        }
        let Some(mirror_id) = row
            .transaction_id
            .as_deref()
            .and_then(crate::rcs_mirror::mirrored_message_id)
        else {
            tx.commit()?;
            return Ok(provider_route(RcsProviderRouteReason::Unidentified));
        };
        let delivered = MirrorKey {
            mirror_id: &mirror_id,
            conversation_id,
            source: MirrorSource::Link,
        };
        let delivered_text = match crate::rcs_mirror::message(&tx, delivered)? {
            Some(message_id) => text_mirror_delivered(&tx, message_id, &mirror_id)?,
            None => false,
        };
        if !delivered_text {
            let now_ms = now_ms();
            let age_ms = now_ms.saturating_sub(row.observed_at_ms);
            let outgoing = row.provider_type != PROVIDER_BOX_INBOX;
            let link_may_still_deliver = (0..RCS_LINK_DELIVERY_GRACE_MS).contains(&age_ms)
                || (0..RCS_SENT_ECHO_GRACE_MS).contains(&age_ms)
                    && outgoing
                    && sent_message_awaits_its_echo(&tx, conversation_id, now_ms)?;
            tx.commit()?;
            return Ok(if link_may_still_deliver {
                RcsProviderRowRouteResult {
                    route: RcsProviderRowRoute::Defer,
                    reason: None,
                }
            } else {
                provider_route(RcsProviderRouteReason::LinkLate)
            });
        }
        record_provider_detector_in_transaction(
            &tx,
            &ctx,
            conversation_id,
            RcsProviderDetector {
                provider_row_id: row.provider_row_id,
                provider_thread_id: row.provider_thread_id,
                provider_type: row.provider_type,
                observed_at_ms: row.observed_at_ms,
                observed_generation: ownership.ownership_generation,
            },
        )?;
        tx.execute(
            "UPDATE rcs_provider_detectors SET resolved=1 WHERE conversation_id=? AND provider_row_id=?",
            params![conversation_id.to_string(), row.provider_row_id],
        )?;
        tx.commit()?;
        Ok(RcsProviderRowRouteResult {
            route: RcsProviderRowRoute::DetectorRecorded,
            reason: None,
        })
    }

    /// Records detector metadata only; this method never writes a vault message.
    pub fn record_rcs_provider_detector(
        &self,
        conversation_id: ConversationId,
        ownership_generation: u64,
        detector: RcsProviderDetector,
    ) -> Result<RcsIdentityOutcome, Error> {
        if detector.provider_row_id < 0
            || detector.provider_thread_id < 0
            || detector.provider_type < 0
        {
            return Err(Error::InvalidRequest("invalid RCS provider detector"));
        }
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            return Ok(RcsIdentityOutcome::Rejected(
                RcsReceiveCode::ConversationUnproven,
            ));
        };
        if ownership.owner != RcsReceiveOwner::Link
            || ownership.ownership_generation != ownership_generation
        {
            return Ok(RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale));
        }
        if !local_gateway(&tx, ctx.device_id)? {
            return Ok(RcsIdentityOutcome::Rejected(
                RcsReceiveCode::GatewayUnavailable,
            ));
        }
        let outcome =
            record_provider_detector_in_transaction(&tx, &ctx, conversation_id, detector)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Freezes link writing and makes provider ownership effective for rows after this floor.
    pub fn begin_rcs_unlink_cutover(
        &self,
        conversation_id: ConversationId,
    ) -> Result<RcsCutover, Error> {
        self.begin_rcs_unlink_cutover_inner(conversation_id, CutoverAuthority::Legacy)
    }

    pub fn begin_rcs_unlink_cutover_if_current(
        &self,
        conversation_id: ConversationId,
        expected_ownership_generation: u64,
    ) -> Result<RcsCutover, Error> {
        self.begin_rcs_unlink_cutover_inner(
            conversation_id,
            CutoverAuthority::LinkedGateway {
                expected_ownership_generation,
            },
        )
    }

    pub fn begin_rcs_owner_unlink_cutover(
        &self,
        conversation_id: ConversationId,
        expected_ownership_generation: u64,
        expected_lifecycle_generation: u64,
    ) -> Result<RcsCutover, Error> {
        self.begin_rcs_unlink_cutover_inner(
            conversation_id,
            CutoverAuthority::OwnerUnlink {
                expected_ownership_generation,
                expected_lifecycle_generation,
            },
        )
    }

    fn begin_rcs_unlink_cutover_inner(
        &self,
        conversation_id: ConversationId,
        authority: CutoverAuthority,
    ) -> Result<RcsCutover, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            return Err(Error::NotFound);
        };
        if ownership.owner != RcsReceiveOwner::Link {
            return Err(Error::InvalidRequest("RCS link is not the current writer"));
        }
        match authority {
            CutoverAuthority::Legacy => {}
            CutoverAuthority::LinkedGateway {
                expected_ownership_generation,
            } => {
                if ownership.ownership_generation != expected_ownership_generation {
                    return Err(Error::InvalidRequest("RCS link is not the current writer"));
                }
                if !unique_current_gateway(&tx, ctx.device_id)? {
                    return Err(Error::InvalidRequest("RCS gateway is not currently linked"));
                }
            }
            CutoverAuthority::OwnerUnlink {
                expected_ownership_generation,
                expected_lifecycle_generation,
            } => {
                if ownership.ownership_generation != expected_ownership_generation {
                    return Err(Error::InvalidRequest("RCS link is not the current writer"));
                }
                let lifecycle = crate::rcs_mapping::recorded_link_lifecycle_metadata(&tx)?;
                if lifecycle.is_none_or(|lifecycle| {
                    lifecycle.state != crate::RcsCapabilityState::Unlinked
                        || lifecycle.generation != expected_lifecycle_generation
                }) || !crate::rcs_send::intentional_unlink_is_current(&tx)?
                {
                    return Err(Error::InvalidRequest("RCS owner unlink is not current"));
                }
            }
        }
        let freeze_detector_floor: i64 = tx.query_row(
            "SELECT MAX(?, ?, COALESCE((SELECT MAX(provider_row_id) FROM rcs_provider_detectors WHERE conversation_id=?), ?))",
            params![ownership.detector_floor, ownership.observed_detector_high_water, conversation_id.to_string(), ownership.detector_floor],
            |row| row.get(0),
        )?;
        let ambiguous_detector_alert: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM rcs_provider_detectors WHERE conversation_id=? AND provider_row_id<=? AND resolved=0)",
            params![conversation_id.to_string(), freeze_detector_floor],
            |row| row.get(0),
        )?;
        let generation = ownership
            .ownership_generation
            .checked_add(1)
            .ok_or(Error::Database)?;
        let alert = load_receive_state(&tx, conversation_id)?
            .ok_or(Error::Database)?
            .alert;
        let alert_code = match alert {
            RcsReceiveAlert::DetectorOverflow => Some("detector_overflow"),
            _ => ambiguous_detector_alert.then_some("ambiguous_provider_window"),
        };
        tx.execute(
            "UPDATE rcs_lane_ownership SET owner=?,ownership_generation=?,history_token=NULL,detector_floor=?,alert_code=? WHERE conversation_id=?",
            params![RcsReceiveOwner::Provider.code(), generation, freeze_detector_floor, alert_code, conversation_id.to_string()],
        )?;
        write_link_owner_google(&tx, conversation_id, None)?;
        write_recovery_state(&tx, conversation_id, None)?;
        publish_metadata(
            &tx,
            &ctx,
            conversation_id,
            None,
            ambiguous_detector_alert || alert == RcsReceiveAlert::DetectorOverflow,
        )?;
        tx.commit()?;
        Ok(RcsCutover {
            owner: RcsReceiveOwner::Provider,
            ownership_generation: generation,
            freeze_detector_floor,
            ambiguous_detector_alert,
        })
    }

    /// Ignores a historical switch at or before the active proof minus the guard band: the proof
    /// already reflects a switch written before its observation, and the band absorbs clock skew
    /// between Google's message time and the phone clock.
    pub fn invalidate_rcs_context_for_google_event(
        &self,
        conversation_id: ConversationId,
        google_conversation_id: &str,
        expected: RcsContextExpectation,
        event_at_ms: Option<i64>,
    ) -> Result<Option<u64>, Error> {
        self.invalidate_rcs_context_for_google_event_inner(
            conversation_id,
            google_conversation_id,
            expected,
            event_at_ms,
            true,
        )
    }

    /// Live switches are authoritative even when their timestamp predates the current proof.
    pub fn invalidate_rcs_context_for_live_google_event(
        &self,
        conversation_id: ConversationId,
        google_conversation_id: &str,
        expected: RcsContextExpectation,
        event_at_ms: Option<i64>,
    ) -> Result<Option<u64>, Error> {
        self.invalidate_rcs_context_for_google_event_inner(
            conversation_id,
            google_conversation_id,
            expected,
            event_at_ms,
            false,
        )
    }

    fn invalidate_rcs_context_for_google_event_inner(
        &self,
        conversation_id: ConversationId,
        google_conversation_id: &str,
        expected: RcsContextExpectation,
        event_at_ms: Option<i64>,
        apply_guard_band: bool,
    ) -> Result<Option<u64>, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(ownership) = load_ownership(&tx, conversation_id)? else {
            return Err(Error::NotFound);
        };
        if ownership.owner != RcsReceiveOwner::Link
            || ownership.ownership_generation != expected.ownership_generation
            || !unique_current_gateway(&tx, ctx.device_id)?
        {
            return Err(Error::InvalidRequest("RCS context is not current"));
        }
        let context: Option<String> = tx
            .query_row(
                "SELECT v FROM metadata WHERE k='rcs_mapping_context_v1'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(context) = context else {
            return Err(Error::InvalidRequest("RCS context is not current"));
        };
        let mut context: serde_json::Value =
            serde_json::from_str(&context).map_err(|_| Error::Database)?;
        let Some(object) = context.as_object_mut() else {
            return Err(Error::Database);
        };
        let matches_context = [
            ("link_generation", expected.link_generation),
            ("session_generation", expected.session_generation),
            ("context_revision", expected.context_revision),
        ]
        .into_iter()
        .all(|(key, expected)| {
            object.get(key).and_then(serde_json::Value::as_u64) == Some(expected)
        }) && object.get("link_state").and_then(serde_json::Value::as_u64)
            == Some(0);
        if !matches_context {
            return Err(Error::InvalidRequest("RCS context is not current"));
        }
        let verified_at_ms: Option<i64> = tx.query_row(
            "SELECT verified_at_ms FROM rcs_conversation_mappings WHERE peppy_conversation_id=? AND google_conversation_id=? AND invalidated_at_ms IS NULL",
            params![conversation_id.to_string(), google_conversation_id],
            |row| row.get(0),
        ).optional()?;
        let Some(verified_at_ms) = verified_at_ms else {
            return Err(Error::InvalidRequest("RCS mapping is not current"));
        };
        if apply_guard_band
            && matches!(event_at_ms, Some(event_at_ms) if event_at_ms > 0 && event_at_ms <= verified_at_ms.saturating_sub(RCS_PROVIDER_GUARD_BAND_MS))
        {
            return Ok(None);
        }
        if let Some(timestamp) = event_at_ms.filter(|timestamp| *timestamp > 0) {
            let key = format!("{RCS_CONSUMED_SWITCH_SIGNAL_PREFIX}{conversation_id}");
            let stored: Option<String> = tx
                .query_row("SELECT v FROM metadata WHERE k=?", [&key], |row| row.get(0))
                .optional()?;
            let stored_timestamp = stored
                .and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
                .and_then(|value| {
                    (value.get("google_conversation_id")?.as_str()? == google_conversation_id)
                        .then(|| value.get("sent_at_ms")?.as_i64())
                        .flatten()
                });
            if stored_timestamp.is_some_and(|stored| timestamp <= stored) {
                return Ok(None);
            }
            let value = serde_json::json!({
                "google_conversation_id": google_conversation_id,
                "sent_at_ms": timestamp,
            });
            tx.execute(
                "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                params![key, value.to_string()],
            )?;
        }
        let revision = expected
            .context_revision
            .checked_add(1)
            .ok_or(Error::InvalidRequest("RCS context revision exhausted"))?;
        object.insert("context_revision".into(), serde_json::Value::from(revision));
        tx.execute(
            "UPDATE metadata SET v=? WHERE k='rcs_mapping_context_v1'",
            [serde_json::to_string(&context).map_err(|_| Error::Database)?],
        )?;
        crate::rcs_mapping::invalidate_mapping(&tx, conversation_id, "google_event")?;
        let mut state = recovery_state_or_proof_floor(&tx, conversation_id)?;
        state.incomplete = true;
        state.resume_hint = None;
        write_recovery_state(&tx, conversation_id, Some(&state))?;
        // Peers learn of the withdrawal now instead of at the next lifecycle record. An
        // observation before linked-since would be ignored by them, and a failed publication
        // must not undo the invalidation.
        let now_ms = crate::notifications::now_ms();
        if crate::rcs_capability::linked_since(&tx, ctx.device_id)?
            .is_none_or(|linked_since_ms| now_ms >= linked_since_ms)
        {
            let savepoint = tx.savepoint()?;
            if crate::publish_rcs_eligibility_for_conversation(
                &savepoint,
                &ctx,
                conversation_id,
                now_ms,
            )
            .is_ok()
            {
                savepoint.commit()?;
            }
        }
        tx.commit()?;
        Ok(Some(revision))
    }
}

/// The newest outbox rowid. A rise across one transaction means it enqueued an envelope.
fn outbox_max_rowid(conn: &Connection) -> Result<i64, Error> {
    conn.query_row("SELECT COALESCE(MAX(rowid), 0) FROM outbox", [], |row| {
        row.get(0)
    })
    .map_err(Into::into)
}

#[allow(clippy::too_many_arguments)]
fn ingest_observation_in_tx(
    tx: &rusqlite::Transaction<'_>,
    ctx: &Ctx<'_>,
    conversation_id: ConversationId,
    ownership_generation: u64,
    record: RcsProjectedRecord,
    sender: Option<RcsGroupSender>,
    provenance: RcsObservationProvenance,
    reply_to_google_message_id: Option<&str>,
) -> Result<(RcsReceiveOutcome, bool), Error> {
    if record.google_message_id.is_empty()
        || record.google_conversation_id.is_empty()
        || record.body.len() > 16_384
    {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
            false,
        ));
    }
    // An invalid reply id is absent, so the record still ingests without a reply link.
    let reply_to_google_message_id =
        reply_to_google_message_id.filter(|id| valid_google_message_id(id));
    let Some(ownership) = load_ownership(tx, conversation_id)? else {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven),
            false,
        ));
    };
    if ownership.owner != RcsReceiveOwner::Link
        || ownership.ownership_generation != ownership_generation
    {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::OwnershipStale),
            false,
        ));
    }
    if !unique_current_gateway(tx, ctx.device_id)? {
        tx.execute(
            "UPDATE rcs_lane_ownership SET alert_code='gateway_unavailable' WHERE conversation_id=?",
            [conversation_id.to_string()],
        )?;
        publish_metadata(tx, ctx, conversation_id, None, true)?;
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::GatewayUnavailable),
            true,
        ));
    }
    let sender_address =
        match admit_group_sender(ctx, tx, conversation_id, &record.direction, sender.as_ref())? {
            Ok(sender_address) => sender_address,
            Err(code) => return Ok((RcsReceiveOutcome::Rejected(code), false)),
        };
    let historical = provenance == RcsObservationProvenance::Historical;
    if historical
        && record
            .sent_at_ms
            .is_none_or(|sent_at_ms| sent_at_ms <= ownership.proof_time_ms)
    {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::ProviderFloor),
            false,
        ));
    }
    let media_routing_tmp = if record.direction == Direction::Outgoing {
        record.tmp_id.clone().or(get_meta(
            tx,
            &rcs_media::echo_identity_key(
                &record.google_conversation_id,
                &record.google_message_id,
            )?,
        )?)
    } else {
        None
    };
    if record.direction == Direction::Outgoing
        && let Some(tmp_id) = media_routing_tmp.as_deref()
        && rcs_media::attachment_for_tmp_id(tx, tmp_id)?.is_some()
    {
        let Some((command, index, message_id)) = rcs_media::echo_slot(
            tx,
            ctx.device_id,
            conversation_id,
            &record.google_conversation_id,
            tmp_id,
        )?
        else {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                false,
            ));
        };
        if media_receive_route_closed(
            tx,
            ctx.device_id,
            conversation_id,
            &record.google_conversation_id,
        )? {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven),
                false,
            ));
        }
        let legacy_key = rcs_media::echo_identity_key(
            &record.google_conversation_id,
            &record.google_message_id,
        )?;
        if get_meta(tx, &legacy_key)?.is_some_and(|existing| existing != tmp_id) {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                false,
            ));
        }
        // The legacy echo key routes captions; only a real media record creates receipt proof.
        if record.tmp_id.as_deref() == Some(tmp_id)
            && media_manifest_proves_echo(&record.attachments)
        {
            let provider_key = media_proof_provider_key(
                &record.google_conversation_id,
                &record.google_message_id,
            )?;
            let slot_key = media_proof_slot_key(command, index);
            let provider = json(&(&record.google_conversation_id, &record.google_message_id))?;
            let existing_provider = get_meta(tx, &provider_key)?;
            let existing_slot = get_meta(tx, &slot_key)?;
            if existing_provider
                .as_deref()
                .is_some_and(|value| value != tmp_id)
                || existing_slot
                    .as_deref()
                    .is_some_and(|value| value != provider)
            {
                return Ok((
                    RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                    false,
                ));
            }
            if existing_provider.is_none() {
                set_meta(tx, &provider_key, tmp_id)?;
            }
            if existing_slot.is_none() {
                set_meta(tx, &slot_key, &provider)?;
            }
        }
        let existing = linked_message(tx, &record)?;
        let capture = if let Some(existing) = existing.filter(|id| *id != message_id) {
            let provider_key = media_proof_provider_key(
                &record.google_conversation_id,
                &record.google_message_id,
            )?;
            let provider = json(&(&record.google_conversation_id, &record.google_message_id))?;
            if get_meta(tx, &provider_key)?.as_deref() != Some(tmp_id)
                || get_meta(tx, &media_proof_slot_key(command, index))?.as_deref()
                    != Some(provider.as_str())
                || !is_unmatched_outgoing_capture(tx, ctx, conversation_id, &record, existing)?
            {
                return Ok((
                    RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                    false,
                ));
            }
            true
        } else {
            false
        };
        let identity = if capture {
            RcsIdentityOutcome::Duplicate
        } else {
            let identity = record_identity(
                tx,
                conversation_id,
                ownership_generation,
                &record.google_message_id,
                &record.google_conversation_id,
                Some(message_id),
                true,
            )?;
            if let RcsIdentityOutcome::Rejected(code) = identity {
                return Ok((RcsReceiveOutcome::Rejected(code), false));
            }
            record_link_report(tx, &mirror_ids(&record), conversation_id, message_id)?;
            identity
        };
        set_meta(tx, &legacy_key, tmp_id)?;
        apply_reported_facts(
            tx,
            ctx,
            conversation_id,
            message_id,
            record.rcs_reported,
            record.e2ee_reported,
        )?;
        return Ok((
            if identity == RcsIdentityOutcome::Duplicate {
                RcsReceiveOutcome::Duplicate
            } else {
                RcsReceiveOutcome::OutgoingMatched
            },
            true,
        ));
    }
    let caption_routing_tmp = if record.direction == Direction::Outgoing {
        record.tmp_id.clone().or(get_meta(
            tx,
            &caption_proof_provider_key(&record.google_conversation_id, &record.google_message_id)?,
        )?)
    } else {
        None
    };
    if record.direction == Direction::Outgoing
        && let Some(tmp_id) = caption_routing_tmp.as_deref()
        && rcs_media::caption_for_tmp_id(tx, tmp_id)?.is_some()
    {
        let Some((command, message_id)) = rcs_media::echo_caption(
            tx,
            ctx.device_id,
            conversation_id,
            &record.google_conversation_id,
            tmp_id,
        )?
        else {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                false,
            ));
        };
        if media_receive_route_closed(
            tx,
            ctx.device_id,
            conversation_id,
            &record.google_conversation_id,
        )? {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven),
                false,
            ));
        }
        if !record.attachments.is_empty() {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                false,
            ));
        }
        let provider_key =
            caption_proof_provider_key(&record.google_conversation_id, &record.google_message_id)?;
        let slot_key = caption_proof_slot_key(command);
        let provider = json(&(&record.google_conversation_id, &record.google_message_id))?;
        let existing_provider = get_meta(tx, &provider_key)?;
        let existing_slot = get_meta(tx, &slot_key)?;
        if existing_provider
            .as_deref()
            .is_some_and(|value| value != tmp_id)
            || existing_slot
                .as_deref()
                .is_some_and(|value| value != provider)
        {
            return Ok((
                RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                false,
            ));
        }
        if existing_provider.is_none() {
            set_meta(tx, &provider_key, tmp_id)?;
        }
        if existing_slot.is_none() {
            set_meta(tx, &slot_key, &provider)?;
        }
        if let Some(existing) = linked_message(tx, &record)?.filter(|id| *id != message_id) {
            if !is_unmatched_outgoing_capture(tx, ctx, conversation_id, &record, existing)? {
                return Ok((
                    RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
                    false,
                ));
            }
            return Ok((RcsReceiveOutcome::Duplicate, true));
        }
        let identity = record_identity(
            tx,
            conversation_id,
            ownership_generation,
            &record.google_message_id,
            &record.google_conversation_id,
            Some(message_id),
            true,
        )?;
        if let RcsIdentityOutcome::Rejected(code) = identity {
            return Ok((RcsReceiveOutcome::Rejected(code), false));
        }
        record_link_report(tx, &mirror_ids(&record), conversation_id, message_id)?;
        apply_reported_facts(
            tx,
            ctx,
            conversation_id,
            message_id,
            record.rcs_reported,
            record.e2ee_reported,
        )?;
        return Ok((
            if identity == RcsIdentityOutcome::Duplicate {
                RcsReceiveOutcome::Duplicate
            } else {
                RcsReceiveOutcome::OutgoingMatched
            },
            true,
        ));
    }
    if record.direction == Direction::Outgoing
        && let Some(tmp_id) = record.tmp_id.as_deref()
        && let Some(message_id) = tx
                .query_row(
                    "SELECT c.message_id FROM rcs_send_ledger l JOIN commands c ON c.command_id=l.command_id WHERE l.tmp_id=? AND l.google_conversation_id=?",
                    params![tmp_id, record.google_conversation_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
    {
            let message_id = message_id.parse().map_err(|_| Error::Database)?;
            // Rolled back with the transaction when the identity is rejected.
            record_link_report(tx, &mirror_ids(&record), conversation_id, message_id)?;
            return Ok(match record_identity(
                tx,
                conversation_id,
                ownership_generation,
                &record.google_message_id,
                &record.google_conversation_id,
                Some(message_id),
                true,
            )? {
                RcsIdentityOutcome::Recorded => {
                    apply_reported_facts(
                        tx,
                        ctx,
                        conversation_id,
                        message_id,
                        record.rcs_reported,
                        record.e2ee_reported,
                    )?;
                    (RcsReceiveOutcome::OutgoingMatched, true)
                }
                RcsIdentityOutcome::Duplicate => {
                    apply_reported_facts(
                        tx,
                        ctx,
                        conversation_id,
                        message_id,
                        record.rcs_reported,
                        record.e2ee_reported,
                    )?;
                    (RcsReceiveOutcome::Duplicate, true)
                }
                RcsIdentityOutcome::Rejected(code) => (RcsReceiveOutcome::Rejected(code), false),
            });
    }
    if one_to_one_receive_closed(tx, conversation_id, Some(&record.google_conversation_id))? {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven),
            false,
        ));
    }
    let message_id = deterministic_message_id(
        ctx,
        &record.google_conversation_id,
        &record.google_message_id,
    )?;
    // Reported before any copy is looked for: a second message reporting one of these ids
    // makes the id untrusted, and then neither message is taken for a stored copy.
    let link_identity = linked_message(tx, &record)?.unwrap_or(message_id);
    record_link_report(tx, &mirror_ids(&record), conversation_id, link_identity)?;
    if captured_text_copy(tx, &record, conversation_id)?.is_some() {
        // The capture stored this text from its copy in the phone's store. The link keeps
        // the id without a message of its own, so a replay is a duplicate as well.
        let identity = record_identity(
            tx,
            conversation_id,
            ownership_generation,
            &record.google_message_id,
            &record.google_conversation_id,
            None,
            false,
        )?;
        if let RcsIdentityOutcome::Rejected(code) = identity {
            return Ok((RcsReceiveOutcome::Rejected(code), false));
        }
        return Ok((RcsReceiveOutcome::Duplicate, true));
    }
    let identity = record_identity(
        tx,
        conversation_id,
        ownership_generation,
        &record.google_message_id,
        &record.google_conversation_id,
        Some(message_id),
        false,
    )?;
    let outcome = match identity {
        RcsIdentityOutcome::Recorded => {
            let unmatched_outgoing = record.direction == Direction::Outgoing;
            let counterpart = one_to_one_counterpart(
                tx,
                conversation_id,
                &record.google_conversation_id,
                record.direction,
            )?;
            let reply_to = match reply_to_google_message_id {
                Some(target) => {
                    let resolved = inbound_reply_target(
                        tx,
                        conversation_id,
                        &record.google_conversation_id,
                        target,
                        message_id,
                    )?;
                    if resolved.is_none() {
                        increment_metadata_counter(tx, RCS_REPLY_UNRESOLVED_COUNTER)?;
                    }
                    resolved
                }
                None => None,
            };
            let payload = MessagePayload {
                reply_to,
                record: MessageRecord {
                    message_id,
                    conversation_id,
                    source_sequence: next_source_sequence(tx, conversation_id, ctx.device_id)?,
                    attachments: Vec::new(),
                },
                source_device_id: ctx.device_id,
                provider_message_id: None,
                sender_address: sender_address.or(counterpart.sender),
                recipients: counterpart.recipients,
                subject: None,
                body: record.body,
                transport: Transport::Rcs,
                direction: record.direction,
                rcs_capture: unmatched_outgoing,
                imported: historical,
                sent_at_ms: record.sent_at_ms,
                ordered_at_ms: None,
                mms_context: None,
            };
            // Captions with media bind their attachments after this insert, so suppression
            // waits for those bindings rather than deciding on a text-only view.
            let inserted = if record.attachments.is_empty() {
                insert_message(tx, &payload)?
            } else {
                insert_message_deferring_suppression(tx, &payload)?
            };
            if inserted != Inserted::New {
                return Err(Error::Database);
            }
            rcs_media::reconcile_staged_states(tx, message_id)?;
            enqueue(
                tx,
                ctx,
                EnvelopePurpose::Event,
                None,
                None,
                &PrivatePayload::Message(payload),
            )?;
            if record.direction == Direction::Incoming && !historical {
                crate::rcs_read::mark_ingested(
                    tx,
                    ctx,
                    &record.google_conversation_id,
                    message_id,
                    record.sent_at_ms,
                )?;
            }
            rcs_media::record_receive_manifest(
                tx,
                message_id,
                ctx.device_id,
                &record.attachments,
                historical,
                ctx,
            )?;
            if unmatched_outgoing {
                let count: i64 = tx.query_row(
                    "SELECT COALESCE(CAST(v AS INTEGER),0) FROM metadata WHERE k='rcs_unmatched_outgoing_count'",
                    [],
                    |row| row.get(0),
                ).optional()?.unwrap_or(0);
                tx.execute(
                    "INSERT INTO metadata(k,v) VALUES('rcs_unmatched_outgoing_count',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                    [(count.checked_add(1).ok_or(Error::Database)?).to_string()],
                )?;
                RcsReceiveOutcome::UnmatchedOutgoing
            } else {
                RcsReceiveOutcome::Inserted
            }
        }
        RcsIdentityOutcome::Duplicate => RcsReceiveOutcome::Duplicate,
        RcsIdentityOutcome::Rejected(code) => {
            return Ok((RcsReceiveOutcome::Rejected(code), false));
        }
    };
    let reported_message_id = tx
        .query_row(
            "SELECT message_id FROM rcs_message_identities WHERE google_message_id=? AND google_conversation_id=? AND conversation_id=?",
            params![record.google_message_id, record.google_conversation_id, conversation_id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .map(|id| id.parse().map_err(|_| Error::Database))
        .transpose()?;
    if let Some(reported_message_id) = reported_message_id {
        if outcome == RcsReceiveOutcome::Duplicate
            && !record.attachments.is_empty()
            && rcs_media::is_authorized_receive_target(tx, ctx.device_id, reported_message_id)?
        {
            rcs_media::record_receive_manifest(
                tx,
                reported_message_id,
                ctx.device_id,
                &record.attachments,
                historical,
                ctx,
            )?;
        }
        apply_reported_facts(
            tx,
            ctx,
            conversation_id,
            reported_message_id,
            record.rcs_reported,
            record.e2ee_reported,
        )?;
    }
    Ok((outcome, true))
}

fn apply_projected_status_in_tx(
    tx: &rusqlite::Transaction<'_>,
    ctx: &Ctx<'_>,
    conversation_id: ConversationId,
    ownership_generation: u64,
    application: RcsStatusApplication,
) -> Result<(RcsReceiveOutcome, bool), Error> {
    let Some(ownership) = load_ownership(tx, conversation_id)? else {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven),
            false,
        ));
    };
    if ownership.owner != RcsReceiveOwner::Link
        || ownership.ownership_generation != ownership_generation
    {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::OwnershipStale),
            false,
        ));
    }
    if !unique_current_gateway(tx, ctx.device_id)? {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::GatewayUnavailable),
            false,
        ));
    }
    if group_receive_closed(tx, conversation_id)? {
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven),
            false,
        ));
    }
    let proof_tmp = get_meta(
        tx,
        &media_proof_provider_key(
            &application.google_conversation_id,
            &application.google_message_id,
        )?,
    )?;
    if let Some(tmp_id) = proof_tmp {
        if application
            .tmp_id
            .as_deref()
            .is_some_and(|supplied| supplied != tmp_id)
            || media_receive_route_closed(
                tx,
                ctx.device_id,
                conversation_id,
                &application.google_conversation_id,
            )?
        {
            return Ok((RcsReceiveOutcome::StatusUnchanged, false));
        }
        let Some((command, index, id)) = rcs_media::echo_slot(
            tx,
            ctx.device_id,
            conversation_id,
            &application.google_conversation_id,
            &tmp_id,
        )?
        else {
            return Ok((RcsReceiveOutcome::StatusUnchanged, false));
        };
        let provider = json(&(
            &application.google_conversation_id,
            &application.google_message_id,
        ))?;
        if get_meta(tx, &media_proof_slot_key(command, index))?.as_deref()
            != Some(provider.as_str())
        {
            return Ok((RcsReceiveOutcome::StatusUnchanged, false));
        }
        let (receipt_changed, aggregate) =
            rcs_media::apply_echo_receipt(tx, ctx, command, index, id, application.status)?;
        let aggregate_changed = if let Some(status) = aggregate
            && apply_status(tx, id, status, true)?
        {
            enqueue(
                tx,
                ctx,
                EnvelopePurpose::Event,
                None,
                None,
                &PrivatePayload::RcsMessageStatus {
                    message_id: id,
                    status,
                    rcs_reported: true,
                },
            )?;
            true
        } else {
            false
        };
        let changed = receipt_changed || aggregate_changed;
        return Ok((
            if changed {
                RcsReceiveOutcome::StatusApplied
            } else {
                RcsReceiveOutcome::StatusUnchanged
            },
            true,
        ));
    }
    let caption_proof_tmp = get_meta(
        tx,
        &caption_proof_provider_key(
            &application.google_conversation_id,
            &application.google_message_id,
        )?,
    )?;
    if let Some(tmp_id) = caption_proof_tmp {
        if application
            .tmp_id
            .as_deref()
            .is_some_and(|supplied| supplied != tmp_id)
            || media_receive_route_closed(
                tx,
                ctx.device_id,
                conversation_id,
                &application.google_conversation_id,
            )?
        {
            return Ok((RcsReceiveOutcome::StatusUnchanged, false));
        }
        let Some((command, id)) = rcs_media::echo_caption(
            tx,
            ctx.device_id,
            conversation_id,
            &application.google_conversation_id,
            &tmp_id,
        )?
        else {
            return Ok((RcsReceiveOutcome::StatusUnchanged, false));
        };
        let provider = json(&(
            &application.google_conversation_id,
            &application.google_message_id,
        ))?;
        if get_meta(tx, &caption_proof_slot_key(command))?.as_deref() != Some(provider.as_str()) {
            return Ok((RcsReceiveOutcome::StatusUnchanged, false));
        }
        let (receipt_changed, aggregate) =
            rcs_media::apply_caption_echo_receipt(tx, command, id, application.status)?;
        let aggregate_changed = if let Some(status) = aggregate
            && apply_status(tx, id, status, true)?
        {
            enqueue(
                tx,
                ctx,
                EnvelopePurpose::Event,
                None,
                None,
                &PrivatePayload::RcsMessageStatus {
                    message_id: id,
                    status,
                    rcs_reported: true,
                },
            )?;
            true
        } else {
            false
        };
        let changed = receipt_changed || aggregate_changed;
        return Ok((
            if changed {
                RcsReceiveOutcome::StatusApplied
            } else {
                RcsReceiveOutcome::StatusUnchanged
            },
            true,
        ));
    }
    let legacy_tmp = get_meta(
        tx,
        &rcs_media::echo_identity_key(
            &application.google_conversation_id,
            &application.google_message_id,
        )?,
    )?;
    if legacy_tmp.is_some()
        || application
            .tmp_id
            .as_deref()
            .map(|tmp| rcs_media::attachment_for_tmp_id(tx, tmp))
            .transpose()?
            .flatten()
            .is_some()
        || application
            .tmp_id
            .as_deref()
            .map(|tmp| rcs_media::caption_for_tmp_id(tx, tmp))
            .transpose()?
            .flatten()
            .is_some()
    {
        return Ok((RcsReceiveOutcome::StatusUnchanged, false));
    }
    let mut message_id: Option<String> = tx.query_row(
        "SELECT message_id FROM rcs_message_identities WHERE google_message_id=? AND google_conversation_id=? AND conversation_id=?",
        params![application.google_message_id, application.google_conversation_id, conversation_id.to_string()],
        |row| row.get(0),
    ).optional()?.flatten();
    if let Some(tmp_id) = application.tmp_id.as_deref() {
        let tmp_message_id: Option<String> = tx
            .query_row(
                "SELECT c.message_id FROM rcs_send_ledger l JOIN commands c ON c.command_id=l.command_id WHERE l.tmp_id=? AND l.google_conversation_id=?",
                params![tmp_id, application.google_conversation_id],
                |row| row.get(0),
        )
        .optional()?;
        if let Some(tmp_message_id) = tmp_message_id.as_deref() {
            match record_identity(
                tx,
                conversation_id,
                ownership_generation,
                &application.google_message_id,
                &application.google_conversation_id,
                Some(tmp_message_id.parse().map_err(|_| Error::Database)?),
                true,
            )? {
                RcsIdentityOutcome::Recorded => {}
                RcsIdentityOutcome::Duplicate => {}
                RcsIdentityOutcome::Rejected(code) => {
                    return Ok((RcsReceiveOutcome::Rejected(code), false));
                }
            }
            if message_id.is_none() {
                message_id = Some(tmp_message_id.to_owned());
            }
        }
    }
    let Some(message_id) = message_id else {
        // The capture holds this text as an ordinary message, which carries no chat status.
        if crate::rcs_mirror::link_left_message_to_capture(
            tx,
            &application.google_message_id,
            conversation_id,
        )? {
            return Ok((RcsReceiveOutcome::StatusUnchanged, true));
        }
        return Ok((
            RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict),
            false,
        ));
    };
    let media_message: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM commands c JOIN rcs_media_send_ledger l ON l.command_id=c.command_id WHERE c.message_id=?)",
        [&message_id],
        |row| row.get(0),
    )?;
    if media_message {
        return Ok((RcsReceiveOutcome::StatusUnchanged, false));
    }
    let message_id: MessageId = message_id.parse().map_err(|_| Error::Database)?;
    let status = match application.status {
        RcsProjectedStatus::Sending => RcsMessageStatus::Sending,
        RcsProjectedStatus::Sent => RcsMessageStatus::Sent,
        RcsProjectedStatus::Failed => RcsMessageStatus::Failed,
        RcsProjectedStatus::Delivered => RcsMessageStatus::Delivered,
        RcsProjectedStatus::Read => RcsMessageStatus::Read,
    };
    if let Some(tmp_id) = application.tmp_id.as_deref() {
        let evidence = match application.status {
            RcsProjectedStatus::Sending => None,
            RcsProjectedStatus::Sent => Some(crate::SendResult::Sent),
            RcsProjectedStatus::Failed => Some(crate::SendResult::FailedConfirmed),
            RcsProjectedStatus::Delivered | RcsProjectedStatus::Read => {
                Some(crate::SendResult::Delivered)
            }
        };
        if let Some(evidence) = evidence {
            crate::reconcile_rcs_tmp_id_in_transaction(
                tx,
                ctx,
                tmp_id,
                &application.google_conversation_id,
                evidence,
            )?;
        }
    }
    if !apply_status(tx, message_id, status, true)? {
        return Ok((RcsReceiveOutcome::StatusUnchanged, true));
    }
    enqueue(
        tx,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::RcsMessageStatus {
            message_id,
            status,
            rcs_reported: true,
        },
    )?;
    Ok((RcsReceiveOutcome::StatusApplied, true))
}

/// The recovery state a new conversation starts with, and whether the history walk must continue.
fn created_recovery_state(
    first_page: Option<&RcsCreateFirstPage>,
    live_max: Option<i64>,
    floor_ms: i64,
) -> (RcsRecoveryState, bool) {
    let Some(page) = first_page else {
        return (
            RcsRecoveryState {
                watermark_ms: floor_ms,
                resume_hint: None,
                incomplete: true,
            },
            true,
        );
    };
    let page_max = page
        .records
        .iter()
        .filter_map(|input| input.record.sent_at_ms)
        .max();
    let all_below_floor = !page.records.is_empty()
        && page
            .records
            .iter()
            .all(|input| input.record.sent_at_ms.is_some_and(|ts| ts <= floor_ms));
    let newest_below_floor = page.newest_ms.is_some_and(|ms| ms > 0 && ms <= floor_ms);
    let target_ms = page_max
        .into_iter()
        .chain(live_max)
        .max()
        .unwrap_or(floor_ms)
        .max(floor_ms);
    if !page.has_more || all_below_floor || newest_below_floor {
        return (
            RcsRecoveryState {
                watermark_ms: target_ms,
                resume_hint: None,
                incomplete: false,
            },
            false,
        );
    }
    let resume_hint = page
        .next_cursor
        .as_deref()
        .filter(|cursor| !cursor.is_empty())
        .map(|cursor| RcsResumeHint {
            target_ms,
            cursor: cursor.to_owned(),
        });
    (
        RcsRecoveryState {
            watermark_ms: floor_ms,
            resume_hint,
            incomplete: true,
        },
        true,
    )
}

#[derive(Clone, Copy)]
struct StoredRcsContextTuple {
    link_generation: u64,
    session_generation: u64,
    context_revision: u64,
}

impl StoredRcsContextTuple {
    fn with_ownership(self, ownership_generation: u64) -> RcsContextExpectation {
        RcsContextExpectation {
            ownership_generation,
            link_generation: self.link_generation,
            session_generation: self.session_generation,
            context_revision: self.context_revision,
        }
    }
}

fn current_context_tuple(conn: &Connection) -> Result<Option<StoredRcsContextTuple>, Error> {
    let context: Option<String> = conn
        .query_row(
            "SELECT v FROM metadata WHERE k='rcs_mapping_context_v1'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(context) = context else {
        return Ok(None);
    };
    let context: serde_json::Value = serde_json::from_str(&context).map_err(|_| Error::Database)?;
    let object = context.as_object().ok_or(Error::Database)?;
    if object.get("link_state").and_then(serde_json::Value::as_u64) != Some(0) {
        return Ok(None);
    }
    let value = |key| {
        object
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .ok_or(Error::Database)
    };
    Ok(Some(StoredRcsContextTuple {
        link_generation: value("link_generation")?,
        session_generation: value("session_generation")?,
        context_revision: value("context_revision")?,
    }))
}

fn receive_context_in_transaction(
    conn: &mut Connection,
    device_id: DeviceId,
    google_conversation_id: &str,
) -> Result<Option<RcsReceiveContext>, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    if !unique_current_gateway(&tx, device_id)? {
        return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
    }
    let Some(lifecycle) = crate::rcs_mapping::recorded_link_lifecycle_metadata(&tx)? else {
        return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
    };
    if lifecycle.state != crate::RcsCapabilityState::Linked {
        return Err(Error::InvalidRequest("local RCS gateway is unavailable"));
    }
    let row = match lane_by_google(&tx, LANE_BY_GOOGLE_ONE_TO_ONE, google_conversation_id)? {
        Some(row) => Some(row),
        None => lane_by_google(&tx, LANE_BY_GOOGLE_GROUP, google_conversation_id)?,
    };
    let Some((conversation_id, google_conversation_id, ownership_generation)) = row else {
        tx.commit()?;
        return Ok(None);
    };
    let conversation_id: ConversationId = conversation_id.parse().map_err(|_| Error::Database)?;
    let context_tuple = current_context_tuple(&tx)?
        .ok_or(Error::InvalidRequest("local RCS context is unavailable"))?;
    let ownership_generation = ownership_generation as u64;
    let context = RcsReceiveContext {
        conversation_id,
        google_conversation_id,
        ownership_generation,
        lifecycle_generation: lifecycle.generation,
        owner: RcsReceiveOwner::Link,
        recovery: recovery_state_or_proof_floor(&tx, conversation_id)?,
        expectation: context_tuple.with_ownership(ownership_generation),
    };
    tx.commit()?;
    Ok(Some(context))
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 4_096
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn validate_provider_row(row: &RcsProviderRow) -> Result<(), Error> {
    if row.provider_row_id < 0
        || row.provider_thread_id < 0
        || row.provider_type < 0
        || row.addresses.is_empty()
        || row.addresses.len() > 100
        || row
            .addresses
            .iter()
            .any(|address| address.trim().is_empty() || address.len() > 512)
    {
        return Err(Error::InvalidRequest("invalid RCS provider row"));
    }
    Ok(())
}

fn media_proof_provider_key(
    google_conversation: &str,
    google_message: &str,
) -> Result<String, Error> {
    Ok(format!(
        "rcs-media-proof-provider:{}",
        json(&(google_conversation, google_message))?
    ))
}

fn media_receive_route_closed(
    conn: &Connection,
    device: DeviceId,
    conversation: ConversationId,
    google_conversation: &str,
) -> Result<bool, Error> {
    if get_meta(conn, &link_owner_google_key(conversation))?.as_deref() != Some(google_conversation)
    {
        return Ok(true);
    }
    if let Some(mapping) = crate::rcs_group::group_mapping(conn, conversation)? {
        return Ok(!mapping.state.receives()
            || mapping.gateway_device_id != device
            || mapping.google_conversation_id != google_conversation);
    }
    one_to_one_receive_closed(conn, conversation, Some(google_conversation))
}

fn is_unmatched_outgoing_capture(
    conn: &Connection,
    ctx: &Ctx<'_>,
    conversation: ConversationId,
    record: &RcsProjectedRecord,
    message_id: MessageId,
) -> Result<bool, Error> {
    let mirror = MirrorKey {
        mirror_id: &record.google_message_id,
        conversation_id: conversation,
        source: MirrorSource::Link,
    };
    if crate::rcs_mirror::message(conn, mirror)? != Some(message_id) {
        return Ok(false);
    }
    let Some(message) = rcs_media::load_message(conn, message_id)? else {
        return Ok(false);
    };
    if message.record.conversation_id != conversation
        || message.source_device_id != ctx.device_id
        || message.direction != Direction::Outgoing
        || message.transport != Transport::Rcs
        || !message.rcs_capture
    {
        return Ok(false);
    }
    let identity_is_uncommanded: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_message_identities WHERE google_message_id=? AND google_conversation_id=? AND conversation_id=? AND message_id=?) AND NOT EXISTS(SELECT 1 FROM commands WHERE message_id=?)",
        params![record.google_message_id, record.google_conversation_id, conversation.to_string(), message_id.to_string(), message_id.to_string()],
        |row| row.get(0),
    )?;
    if !identity_is_uncommanded {
        return Ok(false);
    }
    let mut query = conn.prepare(
        "SELECT google_conversation_id,google_message_id FROM rcs_message_identities WHERE message_id=? AND NOT (google_conversation_id=? AND google_message_id=?)",
    )?;
    let other_identities = query.query_map(
        params![
            message_id.to_string(),
            record.google_conversation_id,
            record.google_message_id
        ],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    for identity in other_identities {
        let (google_conversation, google_message) = identity?;
        if get_meta(
            conn,
            &media_proof_provider_key(&google_conversation, &google_message)?,
        )?
        .is_some()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn media_proof_slot_key(command: CommandId, index: u32) -> String {
    format!("rcs-media-proof-slot:{command}:{index}")
}

fn caption_proof_provider_key(
    google_conversation: &str,
    google_message: &str,
) -> Result<String, Error> {
    Ok(format!(
        "rcs-media-caption-proof-provider:{}",
        json(&(google_conversation, google_message))?
    ))
}

fn caption_proof_slot_key(command: CommandId) -> String {
    format!("rcs-media-caption-proof-slot:{command}")
}

pub(crate) fn text_mirror_delivered(
    conn: &Connection,
    message_id: MessageId,
    mirror_id: &str,
) -> Result<bool, Error> {
    if crate::rcs_mirror::is_text_only(conn, message_id)? {
        return Ok(true);
    }
    let mut statement = conn.prepare(
        "SELECT c.command_id FROM commands c JOIN rcs_media_caption_ledger l ON l.command_id=c.command_id WHERE c.message_id=?",
    )?;
    let commands = statement.query_map([message_id.to_string()], |row| row.get::<_, String>(0))?;
    for command in commands {
        let command: CommandId = command?.parse().map_err(|_| Error::Database)?;
        let Some(caption) = rcs_media::caption_row(conn, command)? else {
            continue;
        };
        let Some(google_conversation) = caption.google_conversation_id.as_deref() else {
            continue;
        };
        let provider = json(&(google_conversation, mirror_id))?;
        if get_meta(
            conn,
            &caption_proof_provider_key(google_conversation, mirror_id)?,
        )?
        .as_deref()
            == Some(caption.tmp_id.as_str())
            && get_meta(conn, &caption_proof_slot_key(command))?.as_deref()
                == Some(provider.as_str())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn media_manifest_proves_echo(attachments: &[RcsIncomingAttachment]) -> bool {
    let [attachment] = attachments else {
        return false;
    };
    attachment.original_index == 0
        && !attachment.media_type.is_empty()
        && attachment.media_type.len() <= 255
        && !attachment.display_name.is_empty()
        && attachment.display_name.len() <= 1024
        && attachment.plaintext_bytes > 0
        && attachment.plaintext_bytes <= i64::MAX as u64
        && (attachment.too_large || !attachment.media_ref.is_empty())
}

#[cfg(test)]
mod media_echo_manifest_tests {
    use super::{RcsIncomingAttachment, media_manifest_proves_echo};

    #[test]
    fn too_large_manifest_needs_one_nonempty_slot_but_no_download_reference() {
        let attachment = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "photo.jpg".into(),
            plaintext_bytes: 100,
            too_large: true,
            media_ref: String::new(),
        };
        assert!(media_manifest_proves_echo(std::slice::from_ref(
            &attachment
        )));
        assert!(!media_manifest_proves_echo(&[
            attachment.clone(),
            attachment.clone()
        ]));
        let mut empty = attachment;
        empty.plaintext_bytes = 0;
        assert!(!media_manifest_proves_echo(&[empty]));
    }
}

/// Every id Google gives one chat message. Its copy in the phone's store carries one of them.
fn mirror_ids(record: &RcsProjectedRecord) -> Vec<String> {
    std::iter::once(&record.google_message_id)
        .chain(&record.alternate_message_ids)
        .cloned()
        .collect()
}

/// Remembers the ids the link reported for one message, under the link's own identity for it,
/// so its copy in the phone's store is recognised later and an id reported for two messages is
/// found out.
fn record_link_report(
    tx: &Connection,
    mirror_ids: &[String],
    conversation_id: ConversationId,
    message_id: MessageId,
) -> Result<(), Error> {
    for mirror_id in mirror_ids {
        let key = MirrorKey {
            mirror_id,
            conversation_id,
            source: MirrorSource::Link,
        };
        crate::rcs_mirror::record(tx, key, message_id)?;
    }
    Ok(())
}

/// The message the link already holds for a record's own Google message id.
fn linked_message(
    tx: &Connection,
    record: &RcsProjectedRecord,
) -> Result<Option<MessageId>, Error> {
    tx.query_row(
        "SELECT message_id FROM rcs_message_identities WHERE google_message_id=? AND google_conversation_id=?",
        params![record.google_message_id, record.google_conversation_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten()
    .map(|message_id| message_id.parse().map_err(|_| Error::Database))
    .transpose()
}

/// The message the capture already stored in this conversation from the copy of a text the link
/// now reports. A message with a picture on either side is never matched: the two copies can
/// hold different media, so both are kept.
fn captured_text_copy(
    tx: &Connection,
    record: &RcsProjectedRecord,
    conversation_id: ConversationId,
) -> Result<Option<MessageId>, Error> {
    if !record.attachments.is_empty() {
        return Ok(None);
    }
    for mirror_id in &mirror_ids(record) {
        let key = MirrorKey {
            mirror_id,
            conversation_id,
            source: MirrorSource::Capture,
        };
        if let Some(message_id) = crate::rcs_mirror::message(tx, key)?
            && crate::rcs_mirror::is_text_only(tx, message_id)?
        {
            return Ok(Some(message_id));
        }
    }
    Ok(None)
}

/// Whether Peppy sent a chat message in this conversation moments ago that the link has not
/// reported back yet. Its copy in the phone's store must not be captured as a second message.
fn sent_message_awaits_its_echo(
    tx: &Connection,
    conversation_id: ConversationId,
    now_ms: i64,
) -> Result<bool, Error> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_send_ledger l JOIN commands c ON c.command_id=l.command_id JOIN messages m ON m.id=c.message_id
          WHERE m.conversation_id=?1 AND l.attempted_at_ms>?2
            AND NOT EXISTS(SELECT 1 FROM rcs_message_identities i WHERE i.message_id=c.message_id))
         OR EXISTS(SELECT 1 FROM rcs_media_caption_ledger l JOIN commands c ON c.command_id=l.command_id JOIN messages m ON m.id=c.message_id
          WHERE m.conversation_id=?1 AND l.permit_at_ms>?2 AND l.state IN ('permit_issued','committed','accepted')
            AND NOT EXISTS(SELECT 1 FROM metadata p WHERE p.k='rcs-media-caption-proof-slot:' || l.command_id))",
        params![conversation_id.to_string(), now_ms.saturating_sub(RCS_SENT_ECHO_GRACE_MS)],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn record_provider_detector_in_transaction(
    tx: &Connection,
    ctx: &Ctx<'_>,
    conversation_id: ConversationId,
    detector: RcsProviderDetector,
) -> Result<RcsIdentityOutcome, Error> {
    let conversation_key = conversation_id.to_string();
    tx.execute(
        "UPDATE rcs_lane_ownership SET observed_detector_high_water=MAX(observed_detector_high_water,?) WHERE conversation_id=?",
        params![detector.provider_row_id, conversation_key],
    )?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_provider_detectors WHERE conversation_id=? AND provider_row_id=?)",
        params![conversation_key, detector.provider_row_id],
        |record| record.get(0),
    )?;
    if exists {
        return Ok(RcsIdentityOutcome::Duplicate);
    }
    tx.execute(
        "DELETE FROM rcs_provider_detectors WHERE conversation_id=? AND provider_row_id IN (SELECT provider_row_id FROM rcs_provider_detectors WHERE conversation_id=? AND resolved=1 AND (SELECT COUNT(*) FROM rcs_provider_detectors WHERE conversation_id=?) >= ? ORDER BY observed_at_ms,provider_row_id LIMIT 1)",
        params![conversation_key, conversation_key, conversation_key, MAX_DETECTORS_PER_CONVERSATION],
    )?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM rcs_provider_detectors WHERE conversation_id=?",
        [conversation_key.as_str()],
        |record| record.get(0),
    )?;
    if count >= MAX_DETECTORS_PER_CONVERSATION {
        tx.execute(
            "UPDATE rcs_lane_ownership SET alert_code='detector_overflow' WHERE conversation_id=?",
            [conversation_key.as_str()],
        )?;
        publish_metadata(tx, ctx, conversation_id, None, true)?;
        return Ok(RcsIdentityOutcome::Recorded);
    }
    tx.execute(
        "INSERT INTO rcs_provider_detectors(conversation_id,provider_row_id,provider_thread_id,provider_type,observed_at_ms,observed_generation,resolved) VALUES(?,?,?,?,?,?,0)",
        params![conversation_key, detector.provider_row_id, detector.provider_thread_id, detector.provider_type, detector.observed_at_ms, detector.observed_generation],
    )?;
    Ok(RcsIdentityOutcome::Recorded)
}

/// Whether a one-to-one conversation no longer receives through the link. It does once it holds a
/// chat proof that is withdrawn, is for another chat, or was made by a send on a thread that
/// carries someone else (`rcs_mapping::receive_guarded`). A caller may hold a receive context
/// from before that change, so new messages and recovery progress check here as well.
fn one_to_one_receive_closed(
    tx: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: Option<&str>,
) -> Result<bool, Error> {
    let closed: Option<bool> = tx
        .query_row(
            "SELECT m.invalidated_at_ms IS NOT NULL OR (?2 IS NOT NULL AND m.google_conversation_id<>?2) OR NOT EXISTS(SELECT 1 FROM metadata guarded WHERE guarded.k='rcs_receive_guarded:' || m.peppy_conversation_id AND guarded.v=CAST(m.mapping_revision AS TEXT)) FROM rcs_conversation_mappings m WHERE m.peppy_conversation_id=?1",
            params![conversation_id.to_string(), google_conversation_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(closed.unwrap_or(false))
}

/// How a one-to-one chat message names the other party, so that it reads like an SMS in the same
/// thread: a reply is addressed from the newest message.
#[derive(Default)]
struct OneToOneCounterpart {
    sender: Option<String>,
    recipients: Vec<String>,
}

/// The proven participant of the one-to-one chat this conversation is mapped to. A group
/// conversation, or one without a current receive-guarded proof for this chat, names no one.
fn one_to_one_counterpart(
    tx: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: &str,
    direction: Direction,
) -> Result<OneToOneCounterpart, Error> {
    let participant: Option<String> = tx
        .query_row(
            "SELECT p.canonical_participant FROM rcs_conversation_mappings m JOIN rcs_mapping_proofs p ON p.peppy_conversation_id=m.peppy_conversation_id AND p.mapping_revision=m.mapping_revision JOIN metadata guarded ON guarded.k='rcs_receive_guarded:' || m.peppy_conversation_id AND guarded.v=CAST(m.mapping_revision AS TEXT) WHERE m.peppy_conversation_id=? AND m.google_conversation_id=? AND m.class='one_to_one' AND m.invalidated_at_ms IS NULL",
            params![conversation_id.to_string(), google_conversation_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(participant) = participant else {
        return Ok(OneToOneCounterpart::default());
    };
    let address = participant
        .strip_prefix("raw:")
        .unwrap_or(&participant)
        .to_owned();
    Ok(match direction {
        Direction::Incoming => OneToOneCounterpart {
            sender: Some(address),
            recipients: Vec::new(),
        },
        Direction::Outgoing => OneToOneCounterpart {
            sender: None,
            recipients: vec![address],
        },
    })
}

/// Resolves who sent one observation. The outer `Err` is a database failure; the inner `Err`
/// rejects the observation. Incoming group messages are attributed only to a current roster
/// member. Anything else is kept unattributed and pauses the mapping so the next snapshot
/// re-proves it (I-9, Q8): it is never attributed to another member.
fn admit_group_sender(
    ctx: &Ctx<'_>,
    tx: &Connection,
    conversation_id: ConversationId,
    direction: &Direction,
    sender: Option<&RcsGroupSender>,
) -> Result<Result<Option<String>, RcsReceiveCode>, Error> {
    let Some(mapping) = crate::rcs_group::group_mapping(tx, conversation_id)? else {
        return Ok(match sender {
            Some(_) => Err(RcsReceiveCode::IdentityConflict),
            None => Ok(None),
        });
    };
    if !mapping.state.receives() {
        return Ok(Err(RcsReceiveCode::ConversationUnproven));
    }
    Ok(match (direction, sender) {
        (Direction::Outgoing, None | Some(RcsGroupSender::SelfSent)) => Ok(None),
        (Direction::Incoming, Some(RcsGroupSender::Address(address)))
            if crate::rcs_group::roster(tx, conversation_id)?.contains(address) =>
        {
            Ok(Some(address.clone()))
        }
        (Direction::Incoming, Some(RcsGroupSender::SelfSent)) | (Direction::Outgoing, Some(_)) => {
            Err(RcsReceiveCode::IdentityConflict)
        }
        (Direction::Incoming, _) => {
            crate::rcs_group::pause_group(
                tx,
                ctx,
                conversation_id,
                crate::notifications::now_ms(),
            )?;
            Ok(None)
        }
    })
}

/// Whether a group conversation has stopped receiving (withdrawn or unlinked).
fn group_receive_closed(conn: &Connection, conversation_id: ConversationId) -> Result<bool, Error> {
    Ok(crate::rcs_group::group_mapping(conn, conversation_id)?
        .is_some_and(|mapping| !mapping.state.receives()))
}

/// Creates the receive lane for a group at its first link. The lane reuses the 1:1 ownership row
/// so ingest, identity, recovery, and detector fences are shared. Existing lanes keep their
/// generation across pauses and re-proofs.
pub(crate) fn ensure_group_receive_lane(
    conn: &Connection,
    conversation_id: ConversationId,
    now_ms: i64,
) -> Result<(), Error> {
    if load_ownership(conn, conversation_id)?.is_some() {
        return Ok(());
    }
    let generation = next_generation(conn, conversation_id)?;
    write_link_generation(
        conn,
        conversation_id,
        generation,
        now_ms,
        now_ms.saturating_sub(RCS_CLAIM_BACKFILL_WINDOW_MS),
    )
}

/// Reclaim only after the caller has checked a fresh exact group observation.
pub(crate) fn reclaim_group_receive_lane(
    conn: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: &str,
    now_ms: i64,
) -> Result<(), Error> {
    if !load_ownership(conn, conversation_id)?
        .is_some_and(|ownership| ownership.owner == RcsReceiveOwner::Provider)
    {
        return Ok(());
    }
    let generation = next_generation(conn, conversation_id)?;
    write_link_generation(
        conn,
        conversation_id,
        generation,
        now_ms,
        now_ms.saturating_sub(RCS_CLAIM_BACKFILL_WINDOW_MS),
    )?;
    write_link_owner_google(conn, conversation_id, Some(google_conversation_id))
}

fn unique_current_gateway(conn: &Connection, device_id: DeviceId) -> Result<bool, Error> {
    let now_ms = crate::notifications::now_ms();
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM rcs_link_status_projection WHERE state='linked' AND availability=1 AND health=1 AND phone_responsive=1 AND observed_at_ms<=? AND observed_at_ms>=?",
        params![now_ms, now_ms - crate::rcs_capability::RCS_CAPABILITY_STALE_MS],
        |row| row.get(0),
    )?;
    Ok(count == 1 && crate::rcs_capability::current_gateway(conn, device_id, now_ms)?)
}

pub(crate) fn local_gateway(conn: &Connection, device_id: DeviceId) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_link_status_projection WHERE gateway_device_id=?)",
        [device_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

/// Installs a fresh Link generation at the proof floor and starts its historical watermark there.
/// `rcs_lane_ownership.history_token` is unused and always written as NULL.
fn write_link_generation(
    conn: &Connection,
    conversation_id: ConversationId,
    generation: i64,
    provider_floor: i64,
    proof_time_ms: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,history_token,detector_floor,proof_time_ms,observed_detector_high_water,alert_code) VALUES(?,?,?,NULL,?,?,?,NULL)
         ON CONFLICT(conversation_id) DO UPDATE SET owner=excluded.owner,ownership_generation=excluded.ownership_generation,history_token=NULL,detector_floor=excluded.detector_floor,proof_time_ms=excluded.proof_time_ms,observed_detector_high_water=excluded.observed_detector_high_water,alert_code=NULL",
        params![conversation_id.to_string(), RcsReceiveOwner::Link.code(), generation, provider_floor, proof_time_ms, provider_floor],
    )?;
    write_recovery_state(
        conn,
        conversation_id,
        Some(&RcsRecoveryState {
            watermark_ms: proof_time_ms,
            resume_hint: None,
            incomplete: false,
        }),
    )
}

const RCS_RECOVERY_VERSION: u32 = 1;
/// Counts inbound replies whose target is not resolved at ingest. The numeric diagnostic is 339, the
/// next free code after the receive and reaction codes (287 to 338, `GoogleMessagesLinkDiagnostics.kt`).
/// The count carries no message text or Google identifiers.
const RCS_REPLY_UNRESOLVED_COUNTER: &str = "rcs_reply_unresolved_count";
/// Same bound as Go's `maxMessageIDBytes` (`gmlink/receive.go`).
const MAX_GOOGLE_MESSAGE_ID_BYTES: usize = 512;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRcsRecovery {
    v: u32,
    watermark_ms: i64,
    resume_hint: Option<RcsResumeHint>,
    incomplete: bool,
}

fn recovery_key(conversation_id: ConversationId) -> String {
    format!("rcs_recovery:{conversation_id}")
}

/// Stores local recovery state; `None` removes it. Never touches replicated conversation metadata.
fn write_recovery_state(
    conn: &Connection,
    conversation_id: ConversationId,
    state: Option<&RcsRecoveryState>,
) -> Result<(), Error> {
    let key = recovery_key(conversation_id);
    match state {
        Some(state) => {
            let stored = StoredRcsRecovery {
                v: RCS_RECOVERY_VERSION,
                watermark_ms: state.watermark_ms,
                resume_hint: state.resume_hint.clone(),
                incomplete: state.incomplete,
            };
            let json = serde_json::to_string(&stored).map_err(|_| Error::Database)?;
            conn.execute(
                "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                params![key, json],
            )?;
        }
        None => {
            conn.execute("DELETE FROM metadata WHERE k=?", [key])?;
        }
    }
    Ok(())
}

fn read_recovery_state(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<RcsRecoveryState>, Error> {
    let json: Option<String> = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [recovery_key(conversation_id)],
            |row| row.get(0),
        )
        .optional()?;
    json.map(|json| {
        let stored: StoredRcsRecovery = serde_json::from_str(&json).map_err(|_| Error::Database)?;
        if stored.v != RCS_RECOVERY_VERSION {
            return Err(Error::Database);
        }
        Ok(RcsRecoveryState {
            watermark_ms: stored.watermark_ms,
            resume_hint: stored.resume_hint,
            incomplete: stored.incomplete,
        })
    })
    .transpose()
}

/// A missing or unreadable record restarts recovery from the ownership proof floor, which only re-traverses
/// history that identity dedupe already absorbs; one bad record never blocks other conversations.
fn recovery_state_or_proof_floor(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<RcsRecoveryState, Error> {
    if let Ok(Some(state)) = read_recovery_state(conn, conversation_id) {
        return Ok(state);
    }
    let proof_time_ms: i64 = conn.query_row(
        "SELECT proof_time_ms FROM rcs_lane_ownership WHERE conversation_id=?",
        [conversation_id.to_string()],
        |row| row.get(0),
    )?;
    Ok(RcsRecoveryState {
        watermark_ms: proof_time_ms,
        resume_hint: None,
        incomplete: true,
    })
}

fn record_identity(
    conn: &Connection,
    conversation_id: ConversationId,
    ownership_generation: u64,
    google_message_id: &str,
    google_conversation_id: &str,
    message_id: Option<MessageId>,
    require_matching_message: bool,
) -> Result<RcsIdentityOutcome, Error> {
    let existing: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT conversation_id,message_id FROM rcs_message_identities WHERE google_message_id=? AND google_conversation_id=?",
            params![google_message_id, google_conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((existing_conversation, existing_message)) = existing {
        if existing_conversation != conversation_id.to_string() {
            return Ok(RcsIdentityOutcome::Rejected(
                RcsReceiveCode::IdentityConflict,
            ));
        }
        if existing_message.is_none() && message_id.is_some() {
            conn.execute(
                "UPDATE rcs_message_identities SET ownership_generation=?,message_id=? WHERE google_message_id=? AND google_conversation_id=?",
                params![ownership_generation, message_id.map(|id| id.to_string()), google_message_id, google_conversation_id],
            )?;
            return Ok(RcsIdentityOutcome::Recorded);
        }
        if require_matching_message
            && let (Some(existing_message), Some(message_id)) = (
                existing_message.as_deref(),
                message_id.map(|id| id.to_string()),
            )
            && existing_message != message_id
        {
            return Ok(RcsIdentityOutcome::Rejected(
                RcsReceiveCode::IdentityConflict,
            ));
        }
        return Ok(RcsIdentityOutcome::Duplicate);
    }
    conn.execute(
        "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES(?,?,?,?,?)",
        params![google_message_id, google_conversation_id, conversation_id.to_string(), ownership_generation, message_id.map(|id| id.to_string())],
    )?;
    Ok(RcsIdentityOutcome::Recorded)
}

/// The one opaque-id rule for Google message ids, shared with Go's `validGoogleMessageID`: non-empty,
/// at most 512 bytes, and no Unicode Cc control character. A Rust string is valid UTF-8 already.
pub(crate) fn valid_google_message_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_GOOGLE_MESSAGE_ID_BYTES && !id.chars().any(char::is_control)
}

/// The local message a reply names, when its Google identity is known in the same merge survivor
/// as the receiving conversation. `own` is the new message, which can never be its own target.
fn inbound_reply_target(
    conn: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: &str,
    google_message_id: &str,
    own: MessageId,
) -> Result<Option<MessageId>, Error> {
    let identity: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT conversation_id,message_id FROM rcs_message_identities WHERE google_message_id=? AND google_conversation_id=?",
            params![google_message_id, google_conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((target_conversation, Some(target_message))) = identity else {
        return Ok(None);
    };
    let target_message: MessageId = target_message.parse().map_err(|_| Error::Database)?;
    if target_message == own {
        return Ok(None);
    }
    let target_conversation: ConversationId =
        target_conversation.parse().map_err(|_| Error::Database)?;
    let target_survivor = conversation_merge::survivor(conn, target_conversation)?;
    let survivor = conversation_merge::survivor(conn, conversation_id)?;
    Ok((target_survivor == survivor).then_some(target_message))
}

pub(crate) fn increment_metadata_counter(conn: &Connection, key: &str) -> Result<(), Error> {
    let count: i64 = conn
        .query_row(
            "SELECT COALESCE(CAST(v AS INTEGER),0) FROM metadata WHERE k=?",
            [key],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![
            key,
            count.checked_add(1).ok_or(Error::Database)?.to_string()
        ],
    )?;
    Ok(())
}

fn deterministic_message_id(
    ctx: &Ctx<'_>,
    google_conversation_id: &str,
    google_message_id: &str,
) -> Result<MessageId, Error> {
    let epoch = ctx.active_epoch.ok_or(Error::Crypto)?;
    let key = ctx.keys.get(&epoch).ok_or(Error::Crypto)?;
    let bytes = compaction_hmac(
        &key.event,
        b"rcs-message-id-v1",
        &[
            google_conversation_id.as_bytes(),
            google_message_id.as_bytes(),
        ],
    );
    let mut uuid_bytes: [u8; 16] = bytes[..16].try_into().map_err(|_| Error::Crypto)?;
    uuid_bytes[6] = (uuid_bytes[6] & 0x0f) | 0x80;
    uuid_bytes[8] = (uuid_bytes[8] & 0x3f) | 0x80;
    Ok(MessageId(Uuid::from_bytes(uuid_bytes)))
}

fn apply_status(
    conn: &Connection,
    message_id: MessageId,
    status: RcsMessageStatus,
    rcs_reported: bool,
) -> Result<bool, Error> {
    if rcs_reported {
        crate::conversation_merge::mark_rcs_reported_for_message(conn, message_id)?;
    }
    let rank = status_rank(status);
    Ok(conn.execute(
        "INSERT INTO rcs_message_status(message_id,status_rank,rcs_reported) VALUES(?,?,?) ON CONFLICT(message_id) DO UPDATE SET status_rank=MAX(rcs_message_status.status_rank,excluded.status_rank),rcs_reported=MAX(rcs_message_status.rcs_reported,excluded.rcs_reported) WHERE excluded.status_rank>rcs_message_status.status_rank OR excluded.rcs_reported>rcs_message_status.rcs_reported",
        params![message_id.to_string(), rank, rcs_reported],
    )? > 0)
}

pub(crate) fn status_rank(status: RcsMessageStatus) -> i64 {
    match status {
        RcsMessageStatus::Sending => 1,
        RcsMessageStatus::Sent => 2,
        RcsMessageStatus::Failed => 3,
        RcsMessageStatus::Delivered => 4,
        RcsMessageStatus::Read => 5,
    }
}

fn status_from_rank(rank: i64) -> Result<RcsMessageStatus, rusqlite::Error> {
    match rank {
        1 => Ok(RcsMessageStatus::Sending),
        2 => Ok(RcsMessageStatus::Sent),
        3 => Ok(RcsMessageStatus::Failed),
        4 => Ok(RcsMessageStatus::Delivered),
        5 => Ok(RcsMessageStatus::Read),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn apply_reported_facts(
    conn: &Connection,
    ctx: &Ctx<'_>,
    conversation_id: ConversationId,
    message_id: MessageId,
    rcs_reported: bool,
    e2ee_reported: Option<bool>,
) -> Result<(), Error> {
    if apply_replicated_reported(conn, message_id, rcs_reported)? {
        let rcs_reported = conn.query_row(
            "SELECT rcs_reported FROM rcs_message_status WHERE message_id=?",
            [message_id.to_string()],
            |row| row.get(0),
        )?;
        enqueue(
            conn,
            ctx,
            EnvelopePurpose::Event,
            None,
            None,
            &PrivatePayload::RcsMessageReported {
                message_id,
                rcs_reported,
            },
        )?;
    }
    if e2ee_reported.is_some() {
        let history_gap = load_receive_state(conn, conversation_id)?
            .map(|state| history_gap(state.alert))
            .unwrap_or(false);
        publish_metadata(conn, ctx, conversation_id, e2ee_reported, history_gap)?;
    }
    Ok(())
}

pub(crate) fn apply_replicated_status(
    conn: &Connection,
    message_id: MessageId,
    status: RcsMessageStatus,
    rcs_reported: bool,
) -> Result<bool, Error> {
    apply_status(conn, message_id, status, rcs_reported)
}

pub(crate) fn apply_replicated_reported(
    conn: &Connection,
    message_id: MessageId,
    rcs_reported: bool,
) -> Result<bool, Error> {
    if rcs_reported {
        crate::conversation_merge::mark_rcs_reported_for_message(conn, message_id)?;
    }
    Ok(conn.execute(
        "INSERT INTO rcs_message_status(message_id,status_rank,rcs_reported) VALUES(?,?,?) ON CONFLICT(message_id) DO UPDATE SET rcs_reported=MAX(rcs_reported,excluded.rcs_reported) WHERE excluded.rcs_reported>rcs_message_status.rcs_reported",
        params![message_id.to_string(), 0, rcs_reported],
    )? > 0)
}

pub(crate) fn apply_replicated_metadata(
    conn: &Connection,
    metadata: &RcsConversationMetadata,
    producer: DeviceId,
    sequence: u64,
) -> Result<bool, Error> {
    apply_metadata(conn, metadata, producer, sequence)
}

fn metadata_clock(conn: &Connection, conversation_id: ConversationId) -> Result<u64, Error> {
    let current: Option<i64> = conn
        .query_row(
            "SELECT logical_revision FROM rcs_conversation_metadata WHERE conversation_id=?",
            [conversation_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    current
        .map(u64::try_from)
        .transpose()
        .map_err(|_| Error::Database)
        .map(|value| value.unwrap_or(0))
}

fn apply_metadata(
    conn: &Connection,
    metadata: &RcsConversationMetadata,
    producer: DeviceId,
    sequence: u64,
) -> Result<bool, Error> {
    if !valid_metadata(metadata, producer) {
        return Ok(false);
    }
    crate::set_meta(conn, "conversation_merge_dirty", "1")?;
    let revision = i64::try_from(metadata.logical_revision).map_err(|_| Error::Database)?;
    let sequence = i64::try_from(sequence).map_err(|_| Error::Database)?;
    conn.execute(
        "INSERT INTO rcs_conversation_metadata(conversation_id,transport,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(?,'rcs',?,?,?,?,?,?) ON CONFLICT(conversation_id) DO UPDATE SET rcs_encryption=excluded.rcs_encryption,rcs_history_gap=excluded.rcs_history_gap,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,producer_device_id=excluded.producer_device_id,source_sequence=excluded.source_sequence WHERE excluded.logical_revision>rcs_conversation_metadata.logical_revision OR (excluded.logical_revision=rcs_conversation_metadata.logical_revision AND excluded.writer_device_id>rcs_conversation_metadata.writer_device_id)",
        params![metadata.conversation_id.to_string(), metadata.rcs_encryption.map(i64::from), metadata.rcs_history_gap, revision, metadata.writer_device_id, producer.to_string(), sequence],
    )?;
    Ok(true)
}

pub(crate) fn valid_metadata(metadata: &RcsConversationMetadata, producer: DeviceId) -> bool {
    metadata.logical_revision > 0
        && metadata.logical_revision < i64::MAX as u64
        && metadata.writer_device_id == producer.to_string()
        && metadata.writer_device_id.parse::<DeviceId>().is_ok()
}

fn history_gap(alert: RcsReceiveAlert) -> bool {
    alert != RcsReceiveAlert::None
}

fn publish_metadata(
    conn: &Connection,
    ctx: &Ctx<'_>,
    conversation_id: ConversationId,
    rcs_encryption: Option<bool>,
    rcs_history_gap: bool,
) -> Result<(), Error> {
    let existing: Option<(Option<i64>, bool)> = conn
        .query_row(
            "SELECT rcs_encryption,rcs_history_gap FROM rcs_conversation_metadata WHERE conversation_id=?",
            [conversation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let rcs_encryption = rcs_encryption.or_else(|| {
        existing
            .as_ref()
            .and_then(|(value, _)| value.map(|value| value != 0))
    });
    if existing.as_ref().is_some_and(|(value, history_gap)| {
        value.map(|value| value != 0) == rcs_encryption && *history_gap == rcs_history_gap
    }) {
        return Ok(());
    }
    let metadata = RcsConversationMetadata {
        conversation_id,
        transport: RcsConversationTransport::Rcs,
        rcs_encryption,
        rcs_history_gap,
        logical_revision: metadata_clock(conn, conversation_id)?
            .checked_add(1)
            .ok_or(Error::Database)?,
        writer_device_id: ctx.device_id.to_string(),
    };
    let (_, sequence) = enqueue(
        conn,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::RcsConversationMetadata(metadata.clone()),
    )?;
    apply_metadata(conn, &metadata, ctx.device_id, sequence).map(|_| ())
}

fn link_owner_google_key(conversation_id: ConversationId) -> String {
    format!("rcs_link_owner_google:{conversation_id}")
}

/// Records the Google conversation id a Link ownership was established under; `None` removes it.
fn write_link_owner_google(
    conn: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: Option<&str>,
) -> Result<(), Error> {
    let key = link_owner_google_key(conversation_id);
    match google_conversation_id {
        Some(value) => conn.execute(
            "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            params![key, value],
        )?,
        None => conn.execute("DELETE FROM metadata WHERE k=?", [key])?,
    };
    Ok(())
}

fn read_link_owner_google(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [link_owner_google_key(conversation_id)],
            |row| row.get(0),
        )
        .optional()?)
}

fn next_generation(conn: &Connection, conversation_id: ConversationId) -> Result<i64, Error> {
    let previous: Option<i64> = conn
        .query_row(
            "SELECT ownership_generation FROM rcs_lane_ownership WHERE conversation_id=?",
            [conversation_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    previous.unwrap_or(0).checked_add(1).ok_or(Error::Database)
}

fn load_ownership(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<RcsOwnership>, Error> {
    let row: Option<(String, i64, i64, i64, i64)> = conn.query_row(
        "SELECT owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water FROM rcs_lane_ownership WHERE conversation_id=?",
        [conversation_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )
    .optional()?;
    row.map(
        |(
            owner,
            ownership_generation,
            detector_floor,
            proof_time_ms,
            observed_detector_high_water,
        )| {
            Ok(RcsOwnership {
                conversation_id,
                owner: RcsReceiveOwner::from_code(&owner)?,
                ownership_generation: ownership_generation as u64,
                detector_floor,
                proof_time_ms,
                observed_detector_high_water,
            })
        },
    )
    .transpose()
}

fn load_receive_state(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<RcsReceiveState>, Error> {
    conn.query_row(
        "SELECT owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water,alert_code FROM rcs_lane_ownership WHERE conversation_id=?",
        [conversation_id.to_string()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get::<_, Option<String>>(5)?)),
    )
    .optional()?
    .map(|(owner, ownership_generation, detector_floor, proof_time_ms, observed_detector_high_water, alert_code)| {
        Ok(RcsReceiveState {
            owner: RcsReceiveOwner::from_code(&owner)?,
            ownership_generation: ownership_generation as u64,
            detector_floor,
            proof_time_ms,
            observed_detector_high_water,
            alert: RcsReceiveAlert::from_code(alert_code.as_deref())?,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientConfig, DatabaseKey, DeviceId, VaultId};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static STATEMENTS: AtomicUsize = AtomicUsize::new(0);

    fn count_statement(_: &str) {
        STATEMENTS.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn outgoing_media_page_statement_count_is_independent_of_page_size() {
        let directory = tempfile::TempDir::new().unwrap();
        let client =
            Client::open(config(&directory), DatabaseKey::new(&[17; 32]).unwrap()).unwrap();
        let mut messages = Vec::new();
        {
            let mut store = client.lock().unwrap();
            store.active_epoch = Some(1);
            for _ in 0..50 {
                let message = MessagePayload {
                    reply_to: None,
                    record: peppy_domain::MessageRecord {
                        message_id: MessageId::new(),
                        conversation_id: ConversationId::new(),
                        source_sequence: peppy_domain::SourceSequence(messages.len() as u64 + 1),
                        attachments: vec![peppy_domain::AttachmentReference {
                            attachment_id: peppy_domain::AttachmentId::new(),
                            pending: true,
                        }],
                    },
                    source_device_id: DeviceId::new(),
                    provider_message_id: None,
                    sender_address: None,
                    recipients: vec![],
                    subject: None,
                    body: "caption".into(),
                    transport: Transport::Rcs,
                    direction: Direction::Outgoing,
                    rcs_capture: false,
                    imported: false,
                    sent_at_ms: Some(1),
                    ordered_at_ms: None,
                    mms_context: None,
                };
                crate::insert_message(&store.conn, &message).unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO commands(command_id,message_id,gateway_device_id) VALUES(?,?,?)",
                        params![crate::CommandId::new().to_string(), message.record.message_id.to_string(), "gateway"],
                    )
                    .unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO rcs_media_send_status(message_id,attachment_index,state) VALUES(?,0,'sending')",
                        [message.record.message_id.to_string()],
                    )
                    .unwrap();
                messages.push(message);
            }
            store.conn.trace(Some(count_statement));
        }
        let count = |size| {
            STATEMENTS.store(0, Ordering::Relaxed);
            let refs: Vec<_> = messages[..size].iter().collect();
            let projection = client.page_rcs_projection(&refs).unwrap();
            assert_eq!(projection.outgoing_media_statuses.len(), size);
            for message in refs {
                let slot = &projection.outgoing_media_statuses[&(message.record.message_id, 0)];
                assert_eq!(
                    slot.attachment_id,
                    message.record.attachments[0].attachment_id
                );
            }
            STATEMENTS.load(Ordering::Relaxed)
        };
        let small = count(10);
        let large = count(50);
        client.lock().unwrap().conn.trace(None);
        assert!(small > 0);
        assert_eq!(small, large);

        let mut changed = messages[0].clone();
        let attachment_id = peppy_domain::AttachmentId::new();
        changed.record.attachments[0].attachment_id = attachment_id;
        let projected = client.page_rcs_projection(&[&changed]).unwrap();
        assert_eq!(
            projected.outgoing_media_statuses[&(changed.record.message_id, 0)].attachment_id,
            attachment_id
        );
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "INSERT INTO rcs_media_send_status(message_id,attachment_index,state) VALUES(?,1,'sending')",
                [changed.record.message_id.to_string()],
            )
            .unwrap();
        assert!(matches!(
            client.page_rcs_projection(&[&changed]),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn page_cancellation_eligibility_matches_point_reads() {
        let directory = tempfile::TempDir::new().unwrap();
        let client =
            Client::open(config(&directory), DatabaseKey::new(&[17; 32]).unwrap()).unwrap();
        let gateway = DeviceId::new();
        let mut messages = Vec::new();
        let mut commands = Vec::new();
        {
            let mut store = client.lock().unwrap();
            store.active_epoch = Some(1);
            // Exercise the point reader's "submitted" branch despite the current ledger constraint.
            store
                .conn
                .execute_batch("PRAGMA foreign_keys=OFF; PRAGMA ignore_check_constraints=ON;")
                .unwrap();
            for index in 0..12 {
                let command = if index == 11 {
                    "00000000-0000-4000-8000-0000000000ab".parse().unwrap()
                } else {
                    crate::CommandId::new()
                };
                let message = MessagePayload {
                    reply_to: None,
                    record: peppy_domain::MessageRecord {
                        message_id: MessageId::new(),
                        conversation_id: ConversationId::new(),
                        source_sequence: peppy_domain::SourceSequence(index + 1),
                        attachments: vec![],
                    },
                    source_device_id: DeviceId::new(),
                    provider_message_id: None,
                    sender_address: None,
                    recipients: vec![],
                    subject: None,
                    body: String::new(),
                    transport: Transport::Rcs,
                    direction: Direction::Outgoing,
                    rcs_capture: false,
                    imported: false,
                    sent_at_ms: Some(1),
                    ordered_at_ms: None,
                    mms_context: None,
                };
                store
                    .conn
                    .execute(
                        "INSERT INTO commands(command_id,message_id,gateway_device_id) VALUES(?,?,?)",
                        params![
                            if index == 11 { command.to_string().to_uppercase() } else { command.to_string() },
                            message.record.message_id.to_string(),
                            gateway.to_string()
                        ],
                    )
                    .unwrap();
                match index {
                    1..=4 => {
                        let state = ["submitted_to_os", "sent", "delivered", "attempt_recorded"]
                            [(index - 1) as usize];
                        store
                            .conn
                            .execute(
                                "INSERT INTO attempts(command_id,state) VALUES(?,?)",
                                params![command.to_string(), state],
                            )
                            .unwrap();
                    }
                    5..=7 => {
                        let producer = if index == 5 { DeviceId::new() } else { gateway };
                        let state = if index == 7 {
                            "failed_confirmed"
                        } else {
                            "sent"
                        };
                        store
                            .conn
                            .execute(
                                "INSERT INTO send_status(command_id,producer_device_id,producer_sequence,state) VALUES(?,?,1,?)",
                                params![command.to_string(), producer.to_string(), state],
                            )
                            .unwrap();
                    }
                    8..=10 => {
                        let state = ["submitted", "accepted", "pending"][(index - 8) as usize];
                        store
                            .conn
                            .execute(
                                "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state) VALUES(?,0,?,?)",
                                params![command.to_string(), peppy_domain::AttachmentId::new().to_string(), state],
                            )
                            .unwrap();
                    }
                    11 => {
                        store
                            .conn
                            .execute(
                                "INSERT INTO attempts(command_id,state) VALUES(?,'sent')",
                                [command.to_string()],
                            )
                            .unwrap();
                    }
                    _ => {}
                }
                messages.push(message);
                commands.push(command);
            }
        }
        let refs: Vec<_> = messages.iter().collect();
        let projection = client.page_rcs_projection(&refs).unwrap();
        let store = client.lock().unwrap();
        let expected_cases = [
            true, false, false, false, true, true, false, true, false, false, true, false,
        ];
        for ((message, command), expected_case) in
            messages.iter().zip(&commands).zip(expected_cases)
        {
            let expected = crate::cancellation_request_eligible(&store.conn, *command).unwrap();
            assert_eq!(expected, expected_case, "point read for {command}");
            let view = projection.send_cancellations[&message.record.message_id]
                .as_ref()
                .unwrap();
            assert_eq!(view.requires_gateway_update, expected, "command {command}");
            assert!(!view.can_request);
        }
        store
            .conn
            .execute(
                "INSERT INTO attempts(command_id,state) VALUES(?,'malformed')",
                [commands[0].to_string()],
            )
            .unwrap();
        assert!(matches!(
            crate::cancellation_request_eligible(&store.conn, commands[0]),
            Err(Error::Database)
        ));
        drop(store);
        assert!(matches!(
            client.page_rcs_projection(&refs),
            Err(Error::Database)
        ));
    }

    #[test]
    fn media_caption_does_not_suppress_an_existing_text_mms_twin() {
        use crate::{ConversationId, MessageRecord, SourceSequence, duplicate_suppression};

        let directory = tempfile::TempDir::new().unwrap();
        let device = DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: directory.path().join("caption-twin.db"),
                vault_id: VaultId::new(),
                device_id: device,
            },
            DatabaseKey::new(&[23; 32]).unwrap(),
        )
        .unwrap();
        let target = ConversationId::new();
        let source = ConversationId::new();
        let payload = |transport: Transport, conversation: ConversationId| MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: conversation,
                source_sequence: SourceSequence(1),
                attachments: Vec::new(),
            },
            source_device_id: device,
            provider_message_id: None,
            sender_address: Some("+15555550100".into()),
            recipients: Vec::new(),
            subject: None,
            body: "same caption".into(),
            transport,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: false,
            sent_at_ms: Some(200_000),
            ordered_at_ms: None,
            mms_context: None,
        };
        let mms = payload(Transport::Mms, source);
        let caption = payload(Transport::Rcs, target);
        let attachment = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "full".into(),
            plaintext_bytes: 1,
            too_large: false,
            media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
        };
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        conn.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            params![source.to_string(), target.to_string()],
        )
        .unwrap();
        insert_message(conn, &mms).unwrap();
        insert_message_deferring_suppression(conn, &caption).unwrap();
        assert!(!duplicate_suppression::is_suppressed(conn, mms.record.message_id).unwrap());

        let tx = conn.transaction().unwrap();
        rcs_media::record_receive_manifest(
            &tx,
            caption.record.message_id,
            device,
            std::slice::from_ref(&attachment),
            false,
            &ctx,
        )
        .unwrap();
        tx.commit().unwrap();
        duplicate_suppression::enqueue_dirty(conn, &target.to_string()).unwrap();
        duplicate_suppression::reconcile_dirty(conn, 10).unwrap();
        assert!(!duplicate_suppression::is_suppressed(conn, mms.record.message_id).unwrap());
    }

    fn config(directory: &tempfile::TempDir) -> ClientConfig {
        ClientConfig {
            database_path: directory.path().join("receive.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        }
    }

    #[test]
    fn cross_country_own_number_collision_does_not_strip_or_match_a_foreign_participant() {
        use crate::{RcsCapabilityState, RcsLinkStatusEvent};
        use peppy_crypto::{create_vault_check_header, derive_root_key};

        const PASSPHRASE: &str = "correct horse battery staple";
        const SIM_OWN: &str = "+12032371234";
        const SIM_OWN_NATIONAL: &str = "2032371234";
        const FOREIGN: &str = "+442032371234";
        const ALEX: &str = "+14155552671";
        const SAM: &str = "+14155552672";

        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = crate::KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key(PASSPHRASE, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let config = ClientConfig {
            database_path: directory.path().join("collision.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config.clone(), DatabaseKey::new(&[17; 32]).unwrap()).unwrap();
        client.unlock(&profile, &header, PASSPHRASE).unwrap();
        let now = crate::notifications::now_ms();
        client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: config.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 1,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &[],
                now,
            )
            .unwrap();
        client
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
            .unwrap();
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                [serde_json::json!({
                    "link_generation": 1,
                    "session_generation": 1,
                    "context_revision": 1,
                    "link_state": 0,
                })
                .to_string()],
            )
            .unwrap();
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "INSERT INTO contact_books(id,owner_device_id,generation,state,body,forgotten) VALUES(?,?,1,'active',?,0)",
                params![
                    ConversationId::new().to_string(),
                    config.device_id.to_string(),
                    r#"{"region":"US"}"#
                ],
            )
            .unwrap();
        // The device's MMS own number is national, so only the US region can match it to SIM_OWN.
        client.set_mms_own_address("sim", SIM_OWN_NATIONAL).unwrap();

        // A linked two-member group whose roster is exactly ALEX and SAM.
        let participant = |number: &str, is_self: bool| {
            serde_json::json!({
                "participant_id": format!("p-{number}"),
                "identifier_type": 1,
                "raw_number": number,
                "formatted_number": number,
                "participant_id_present": true,
                "number_present": true,
                "visible": true,
                "self": is_self,
                "canonical_address": number,
                "canonical_address_present": true,
                "display_name": "",
            })
        };
        let group = serde_json::json!({
            "google_conversation_id": "g-weekend",
            "conversation_type": 2,
            "conversation_status": 1,
            "classification": "eligible",
            "group": true,
            "visible_non_self_count": 2,
            "last_message_ms": now,
            "participants": [participant(SIM_OWN, true), participant(ALEX, false), participant(SAM, false)],
            "name": "Weekend",
            "is_group_chat": true,
            "read_only": false,
            "invisible_participant_count": 0,
            "member_digest": "digest-2",
        });
        let snapshot = serde_json::json!({
            "code": "conversation_candidate_snapshot",
            "snapshot_token": "1:2:1",
            "generation": 1,
            "stream_epoch": 2,
            "revision": 1,
            "run_incarnation": "run",
            "pairing_evidence_id": "pairing",
            "complete": true,
            "conversations": [group],
        })
        .to_string();
        client.ingest_group_candidates(&snapshot, now).unwrap();

        // The provider row names the foreign number, whose national digits equal the SIM number's.
        let row = RcsProviderRow {
            provider_row_id: 1,
            provider_thread_id: 7,
            provider_type: 2,
            observed_at_ms: now,
            transaction_id: None,
            addresses: vec![ALEX.into(), SAM.into(), FOREIGN.into()],
            restricted: true,
            text_only: true,
        };
        let result = client
            .route_rcs_provider_row_result_at(row, move || now)
            .unwrap();
        assert!(matches!(result.route, RcsProviderRowRoute::Alert));

        // Positive control: the same group with the SIM's national number in place of the foreign
        // number resolves to the linked group lane. Observed past the guard band with no Google
        // message id, the link has not proven delivery, so the provider keeps the row.
        let positive = RcsProviderRow {
            provider_row_id: 2,
            provider_thread_id: 7,
            provider_type: 2,
            observed_at_ms: now + RCS_PROVIDER_GUARD_BAND_MS + 1,
            transaction_id: None,
            addresses: vec![ALEX.into(), SAM.into(), SIM_OWN_NATIONAL.into()],
            restricted: true,
            text_only: true,
        };
        let positive_result = client
            .route_rcs_provider_row_result_at(positive, move || now)
            .unwrap();
        assert_eq!(
            positive_result,
            RcsProviderRowRouteResult {
                route: RcsProviderRowRoute::Provider,
                reason: Some(RcsProviderRouteReason::Unidentified),
            }
        );
    }

    #[test]
    fn status_merge_keeps_reported_evidence_when_rank_does_not_improve() {
        let directory = tempfile::TempDir::new().unwrap();
        let client =
            Client::open(config(&directory), DatabaseKey::new(&[17; 32]).unwrap()).unwrap();
        let store = client.lock().unwrap();
        let equal_rank = MessageId::new();
        let higher_rank = MessageId::new();

        assert!(apply_status(&store.conn, equal_rank, RcsMessageStatus::Read, false).unwrap());
        assert!(apply_status(&store.conn, equal_rank, RcsMessageStatus::Sent, true).unwrap());
        assert!(apply_status(&store.conn, higher_rank, RcsMessageStatus::Sent, true).unwrap());
        assert!(apply_status(&store.conn, higher_rank, RcsMessageStatus::Read, false).unwrap());

        for message_id in [equal_rank, higher_rank] {
            assert_eq!(
                store
                    .conn
                    .query_row(
                        "SELECT status_rank,rcs_reported FROM rcs_message_status WHERE message_id=?",
                        [message_id.to_string()],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
                    )
                    .unwrap(),
                (5, true)
            );
        }
    }
}

#[cfg(test)]
mod receive_context_snapshot_tests {
    use super::*;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn receive_context_uses_one_snapshot_across_authority_and_mapping_reads() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("receive-context-snapshot.sqlite");
        let mut reader = Connection::open(&path).unwrap();
        reader.pragma_update(None, "journal_mode", "WAL").unwrap();
        reader
            .execute_batch(
                "CREATE TABLE metadata(k TEXT PRIMARY KEY,v TEXT NOT NULL);
                 CREATE TABLE rcs_link_status_projection(gateway_device_id TEXT PRIMARY KEY,state TEXT NOT NULL,availability INTEGER NOT NULL,health INTEGER NOT NULL,phone_responsive INTEGER NOT NULL,observed_at_ms INTEGER NOT NULL);
                 CREATE TABLE rcs_lane_ownership(conversation_id TEXT PRIMARY KEY,owner TEXT NOT NULL,ownership_generation INTEGER NOT NULL,history_token TEXT);
                 CREATE TABLE rcs_conversation_mappings(peppy_conversation_id TEXT PRIMARY KEY,google_conversation_id TEXT NOT NULL,mapping_revision INTEGER NOT NULL,invalidated_at_ms INTEGER);
                 CREATE TABLE rcs_group_mapping(conversation_id TEXT PRIMARY KEY,google_conversation_id TEXT NOT NULL,state TEXT NOT NULL);",
            )
            .unwrap();
        let device_id = DeviceId::new();
        let conversation_id = ConversationId::new();
        let now_ms = crate::notifications::now_ms();
        reader
            .execute(
                "INSERT INTO rcs_link_status_projection VALUES(?,?,?,?,?,?)",
                params![device_id.to_string(), "linked", true, true, true, now_ms],
            )
            .unwrap();
        for (key, value) in [
            ("rcs_link_lifecycle_v1", "\"linked\""),
            ("rcs_link_lifecycle_observed_at_ms_v1", &now_ms.to_string()),
            ("rcs_link_lifecycle_generation_v1", "1"),
        ] {
            reader
                .execute("INSERT INTO metadata(k,v) VALUES(?,?)", params![key, value])
                .unwrap();
        }
        reader
            .execute(
                "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?)",
                [serde_json::json!({
                    "link_generation": 3,
                    "session_generation": 4,
                    "context_revision": 5,
                    "link_state": 0
                })
                .to_string()],
            )
            .unwrap();
        reader
            .execute(
                "INSERT INTO rcs_lane_ownership VALUES(?,'link',7,NULL)",
                [conversation_id.to_string()],
            )
            .unwrap();
        reader
            .execute(
                "INSERT INTO metadata(k,v) VALUES(?,?)",
                params![
                    format!("rcs_recovery:{conversation_id}"),
                    r#"{"v":1,"watermark_ms":100,"resume_hint":{"target_ms":200,"cursor":"cursor"},"incomplete":true}"#
                ],
            )
            .unwrap();
        reader
            .execute(
                "INSERT INTO rcs_conversation_mappings VALUES(?,'google-conversation',1,NULL)",
                [conversation_id.to_string()],
            )
            .unwrap();
        reader
            .execute(
                "INSERT INTO metadata(k,v) VALUES(?,'1')",
                [format!("rcs_receive_guarded:{conversation_id}")],
            )
            .unwrap();
        reader
            .execute(
                "INSERT INTO metadata(k,v) VALUES(?,?)",
                params![
                    format!("rcs_link_owner_google:{conversation_id}"),
                    "google-conversation"
                ],
            )
            .unwrap();

        let wait = Duration::from_secs(10);
        let (paused_tx, paused_rx) = mpsc::channel::<()>();
        let (resume_tx, resume_rx) = mpsc::channel::<()>();
        let mut paused = false;
        // Pause the reader at its first read of the lane table: the authority
        // reads have already run inside the deferred transaction, so the read
        // snapshot is pinned there, and the lane read is not yet executed.
        reader.authorizer(Some(move |context: AuthContext<'_>| {
            let lane_read = matches!(
                context.action,
                AuthAction::Read {
                    table_name: "rcs_lane_ownership",
                    ..
                }
            );
            if lane_read && !paused {
                paused = true;
                let _ = paused_tx.send(());
                if resume_rx.recv_timeout(wait).is_err() {
                    return Authorization::Deny;
                }
            }
            Authorization::Allow
        }));
        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            let writer = Connection::open(writer_path).unwrap();
            paused_rx
                .recv_timeout(wait)
                .expect("reader should pause before the lane read");
            writer
                .execute(
                    "UPDATE rcs_conversation_mappings SET invalidated_at_ms=?",
                    [now_ms + 1],
                )
                .unwrap();
            writer
                .execute(
                    "UPDATE metadata SET v='2' WHERE k='rcs_link_lifecycle_generation_v1'",
                    [],
                )
                .unwrap();
            writer
                .execute(
                    "UPDATE metadata SET v=? WHERE k='rcs_mapping_context_v1'",
                    [serde_json::json!({
                        "link_generation": 30,
                        "session_generation": 40,
                        "context_revision": 50,
                        "link_state": 0
                    })
                    .to_string()],
                )
                .unwrap();
            resume_tx.send(()).unwrap();
        });
        let context = receive_context_in_transaction(&mut reader, device_id, "google-conversation")
            .unwrap()
            .expect(
                "receive context must be read from one snapshot taken before the writer committed",
            );
        writer.join().unwrap();

        assert_eq!(context.conversation_id, conversation_id);
        assert_eq!(context.google_conversation_id, "google-conversation");
        assert_eq!(context.ownership_generation, 7);
        assert_eq!(context.lifecycle_generation, 1);
        assert_eq!(
            context.recovery,
            RcsRecoveryState {
                watermark_ms: 100,
                resume_hint: Some(RcsResumeHint {
                    target_ms: 200,
                    cursor: "cursor".into(),
                }),
                incomplete: true,
            }
        );
        assert_eq!(
            context.expectation,
            RcsContextExpectation {
                ownership_generation: 7,
                link_generation: 3,
                session_generation: 4,
                context_revision: 5,
            }
        );
    }
}

#[cfg(test)]
mod reply_id_tests {
    use super::valid_google_message_id;

    #[test]
    fn google_message_ids_are_bounded_and_free_of_control_characters() {
        assert!(valid_google_message_id("Mx-1"));
        assert!(!valid_google_message_id(""));
        assert!(!valid_google_message_id("a\tb"));
        assert!(!valid_google_message_id("a\nb"));
        assert!(valid_google_message_id(&"x".repeat(512)));
        assert!(!valid_google_message_id(&"x".repeat(513)));
    }
}
