use crate::{
    ConversationId, Error, RCS_CANONICALIZER_REVISION, RcsCapabilityState, RcsContextTuple,
    rcs_native::{
        NativeCarrierRouteBinding, NativeRcsEvidence, NativeRcsOutgoing, NativeSettingsCurrentness,
        NativeSettingsProvenance,
    },
};
use phonenumber::{Mode, parse};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const RCS_MAPPING_PROOF_VERSION: u32 = 2;
pub const RCS_MAPPING_FRESHNESS_MS: i64 = 30_000;
const MAX_RCS_BOOTSTRAP_CANDIDATES: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsMappingClass {
    OneToOne,
    SelfChat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RcsLinkState {
    Linked,
    Unlinked,
    NeedsRelink,
    SignedOut,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RcsConversationType {
    Rcs,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RcsSendMode {
    Automatic,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RcsParticipantObservation {
    pub identity: String,
    pub google_participant_id: String,
    pub identifier_type: i32,
    pub is_visible: bool,
    pub is_me: bool,
}

/// Host facts required to construct an exact, local-only mapping proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RcsMappingObservation {
    pub google_conversation_id: String,
    /// Number of eligible Google candidates from a completed, target- and session-scoped lookup.
    /// Partial indexes and targeted fetches cannot attest uniqueness.
    pub google_candidate_count: u32,
    pub participants: Vec<RcsParticipantObservation>,
    pub conversation_type: RcsConversationType,
    pub status: String,
    pub send_mode: RcsSendMode,
    pub read_only: bool,
    pub default_outgoing: bool,
    pub selected_sim_id: String,
    pub selected_sim_own_identity: String,
    pub carrier_binding: NativeCarrierRouteBinding,
    pub outgoing: NativeRcsOutgoing,
    pub native_evidence: NativeRcsEvidence,
    pub identity_region: String,
    pub observed_at_ms: i64,
    pub link_generation: u64,
    pub session_generation: u64,
    /// Monotonic gateway-wide context revision (region, SIM, own identity, canonicalizer, link).
    pub context_revision: u64,
    pub canonicalizer_revision: u32,
    pub mapping_revision: u64,
    pub link_state: RcsLinkState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsMappingRefusal {
    StaleObservation,
    GoogleConversationAmbiguous,
    LinkUnavailable,
    IneligibleConversation,
    InvalidIdentity,
    ParticipantAmbiguous,
    SelfChatMismatch,
    PeppyConversationMissing,
    PeppyConversationAmbiguous,
    MappingConflict,
    NonMonotonicRevision,
    RetiredContext,
    PeppyConversationUncertain,
    SelfChatUnsupported,
    /// The command being sent is not addressed to exactly the chat's participant.
    RecipientMismatch,
}

impl RcsMappingRefusal {
    pub const fn code(self) -> &'static str {
        match self {
            Self::StaleObservation => "stale_observation",
            Self::GoogleConversationAmbiguous => "google_conversation_ambiguous",
            Self::LinkUnavailable => "link_unavailable",
            Self::IneligibleConversation => "ineligible_conversation",
            Self::InvalidIdentity => "invalid_identity",
            Self::ParticipantAmbiguous => "participant_ambiguous",
            Self::SelfChatMismatch => "self_chat_mismatch",
            Self::PeppyConversationMissing => "peppy_conversation_missing",
            Self::PeppyConversationAmbiguous => "peppy_conversation_ambiguous",
            Self::MappingConflict => "mapping_conflict",
            Self::NonMonotonicRevision => "nonmonotonic_revision",
            Self::RetiredContext => "retired_context",
            Self::PeppyConversationUncertain => "peppy_conversation_uncertain",
            Self::SelfChatUnsupported => "self_chat_unsupported",
            Self::RecipientMismatch => "recipient_mismatch",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsMappingOutcome {
    Mapped(RcsMapping),
    Refused(RcsMappingRefusal),
}

/// Read-only resolution of a bootstrap candidate to its single local conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsBootstrapResolution {
    Resolved {
        conversation_id: ConversationId,
    },
    Missing,
    Ambiguous,
    Uncertain,
    InvalidIdentity,
    AlreadyMappedElsewhere,
    Unanchored,
    /// Eligible for a new 1:1 conversation: the candidate's activity is after the creation floor.
    Create,
    /// Known but too old to create a conversation for.
    Dormant,
    /// Cannot decide yet: the link is not caught up or has no linked-since proof.
    Deferred,
}

/// One bootstrap candidate: a participant, its Google conversation, and its recent activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcsBootstrapCandidate<'a> {
    pub participant_identity: &'a str,
    pub google_conversation_id: &'a str,
    pub last_message_ms: Option<i64>,
    pub live_trigger_sent_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsMappingProof {
    pub canonical_participant: String,
    pub identity_region: String,
    pub own_identity: String,
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsMapping {
    pub conversation_id: ConversationId,
    pub google_conversation_id: String,
    pub class: RcsMappingClass,
    pub proof_version: u32,
    pub proof: RcsMappingProof,
    pub mapping_revision: u64,
    pub verified_at_ms: i64,
}

pub(crate) fn verify_and_store(
    conn: &Connection,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<RcsMappingOutcome, Error> {
    verify_and_store_at(conn, observation, None, now_ms)
}

/// Verifies the bound target of one pending command. The mapping is stored on the command's own
/// conversation, and only when its single recipient is the chat's participant. The thread's
/// contents prove the destination when any proven address alias points elsewhere.
pub(crate) fn verify_and_store_for_send(
    conn: &Connection,
    observation: &RcsMappingObservation,
    command: &crate::MessagePayload,
    now_ms: i64,
) -> Result<(RcsMappingOutcome, bool), Error> {
    verify_and_store_at_with_kind(conn, observation, Some(command), now_ms)
}

fn verify_and_store_at(
    conn: &Connection,
    observation: &RcsMappingObservation,
    command: Option<&crate::MessagePayload>,
    now_ms: i64,
) -> Result<RcsMappingOutcome, Error> {
    verify_and_store_at_with_kind(conn, observation, command, now_ms).map(|(outcome, _)| outcome)
}

fn verify_and_store_at_with_kind(
    conn: &Connection,
    observation: &RcsMappingObservation,
    command: Option<&crate::MessagePayload>,
    now_ms: i64,
) -> Result<(RcsMappingOutcome, bool), Error> {
    if let Some(refusal) = advance_context(conn, observation, now_ms)? {
        return Ok((RcsMappingOutcome::Refused(refusal), false));
    }
    let (outcome, plan, retirable) = verify_with_plan(conn, observation, command, now_ms)?;
    let RcsMappingOutcome::Mapped(mapping) = &outcome else {
        if refusal_withdraws_mappings(&outcome, command.is_some()) {
            invalidate_for_refusal(conn, observation, refusal_code(&outcome))?;
        }
        return Ok((outcome, retirable));
    };
    // A conversation is either a 1:1 or a group mapping, never both (B2).
    if crate::rcs_group::has_group_mapping(conn, mapping.conversation_id)? {
        return Ok((
            RcsMappingOutcome::Refused(RcsMappingRefusal::MappingConflict),
            true,
        ));
    }
    put(conn, mapping)?;
    if let Some(plan) = plan {
        for (address, holder) in plan.addresses {
            if holder != Some(mapping.conversation_id) {
                conn.execute(
                    "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
                    params![address, mapping.conversation_id.to_string()],
                )?;
            }
        }
        drain_pending_international_aliases(conn)?;
    }
    let thread_guarded = match command {
        None => true,
        Some(_) => matches!(
            indexed_thread(
                conn,
                mapping.conversation_id,
                &mapping.proof.canonical_participant
            )?,
            IndexedThread::OneToOne
        ),
    };
    if thread_guarded {
        record_receive_guard(conn, mapping)?;
    }
    Ok((outcome, false))
}

/// Metadata key holding the mapping revision whose thread passed the one-to-one guard. The link
/// receives into a conversation only on such a revision: a send proves its own recipient, not
/// that the thread carries no one else.
const RECEIVE_GUARD_KEY_PREFIX: &str = "rcs_receive_guarded:";

fn record_receive_guard(conn: &Connection, mapping: &RcsMapping) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![
            format!("{RECEIVE_GUARD_KEY_PREFIX}{}", mapping.conversation_id),
            mapping.mapping_revision.to_string()
        ],
    )?;
    Ok(())
}

/// Whether the link may receive into the mapping's conversation: its current revision is the one
/// whose thread passed the guard.
pub(crate) fn receive_guarded(conn: &Connection, mapping: &RcsMapping) -> Result<bool, Error> {
    let guarded_revision: Option<String> = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!(
                "{RECEIVE_GUARD_KEY_PREFIX}{}",
                mapping.conversation_id
            )],
            |row| row.get(0),
        )
        .optional()?;
    Ok(guarded_revision == Some(mapping.mapping_revision.to_string()))
}

/// Advances the link context from one observation with the 1:1 rules. `None` means the context is
/// current; `Some` is the refusal. Shared by 1:1 verification and the group route step.
fn advance_context(
    conn: &Connection,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<Option<RcsMappingRefusal>, Error> {
    if !is_fresh(now_ms, observation.observed_at_ms) {
        return Ok(Some(RcsMappingRefusal::StaleObservation));
    }
    if observation.canonicalizer_revision != RCS_CANONICALIZER_REVISION {
        update_context(conn, observation)?;
        return Ok(Some(RcsMappingRefusal::IneligibleConversation));
    }
    match update_context(conn, observation)? {
        ContextUpdate::Retired => return Ok(Some(RcsMappingRefusal::RetiredContext)),
        ContextUpdate::Changed => invalidate_all_mappings(conn, "context_changed")?,
        ContextUpdate::Unchanged | ContextUpdate::Advanced => {}
    }
    if observation.link_state == RcsLinkState::Linked {
        record_prior_link(conn)?;
    }
    record_accepted_carrier_route(conn, observation, now_ms)?;
    Ok(None)
}

/// The group route step: advances the link context from a route observation exactly as the 1:1
/// route step does, without a 1:1 mapping verdict. A group-only link has never written this
/// context, so its confirmed identity comes from here. Returns `false` when the context is not
/// current. The group proof that follows still checks the same context at the target observation.
pub(crate) fn advance_group_route_context(
    conn: &Connection,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<bool, Error> {
    Ok(advance_context(conn, observation, now_ms)?.is_none())
}

/// A refusal that says nothing against the chat's stored mapping leaves it in place: a stale
/// revision, or a command that is simply not this chat's.
fn refusal_withdraws_mappings(outcome: &RcsMappingOutcome, for_send: bool) -> bool {
    match outcome {
        RcsMappingOutcome::Refused(RcsMappingRefusal::NonMonotonicRevision) => false,
        RcsMappingOutcome::Refused(
            RcsMappingRefusal::RecipientMismatch
            | RcsMappingRefusal::PeppyConversationMissing
            | RcsMappingRefusal::PeppyConversationAmbiguous,
        ) => !for_send,
        _ => true,
    }
}

fn refusal_code(outcome: &RcsMappingOutcome) -> &'static str {
    match outcome {
        RcsMappingOutcome::Refused(reason) => reason.code(),
        RcsMappingOutcome::Mapped(_) => unreachable!(),
    }
}

/// The 1:1 observation checks shared by mapping verification and the created-mapping path. Pure:
/// it reads no store state, so its refusals never depend on the local thread.
struct VerifiedOneToOneObservation {
    class: RcsMappingClass,
    participant: String,
    own_identity: String,
    digest: [u8; 32],
}

fn verify_one_to_one_observation(
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<VerifiedOneToOneObservation, RcsMappingRefusal> {
    if !is_fresh(now_ms, observation.observed_at_ms) {
        return Err(RcsMappingRefusal::StaleObservation);
    }
    if observation.google_candidate_count != 1
        || !observation.native_evidence.lookup_complete
        || observation.native_evidence.google_candidate_count != 1
    {
        return Err(RcsMappingRefusal::GoogleConversationAmbiguous);
    }
    if observation.link_state != RcsLinkState::Linked {
        return Err(RcsMappingRefusal::LinkUnavailable);
    }
    if observation.google_conversation_id.is_empty()
        || observation.conversation_type != RcsConversationType::Rcs
        || observation.status != "eligible"
        || observation.send_mode != RcsSendMode::Automatic
        || observation.read_only
        || observation.default_outgoing != !observation.outgoing.outgoing_id.is_empty()
        || observation.selected_sim_id.is_empty()
        || observation.identity_region.is_empty()
    {
        return Err(RcsMappingRefusal::IneligibleConversation);
    }

    let own_identity = canonical_e164(&observation.selected_sim_own_identity)
        .ok_or(RcsMappingRefusal::InvalidIdentity)?;
    let visible = validated_visible_participants(observation)?;

    if !native_observation_is_current(observation, now_ms, &own_identity) {
        return Err(RcsMappingRefusal::IneligibleConversation);
    }

    if visible
        .iter()
        .filter(|participant| participant.is_me)
        .any(|participant| {
            canonical_identity(&participant.identity).as_deref() != Some(own_identity.as_str())
        })
    {
        return Err(RcsMappingRefusal::SelfChatMismatch);
    }

    let non_self = visible
        .iter()
        .filter(|participant| !participant.is_me)
        .collect::<Vec<_>>();
    let (class, participant) = if non_self.is_empty() {
        if visible.iter().all(|participant| {
            participant.is_me
                && canonical_identity(&participant.identity).as_deref()
                    == Some(own_identity.as_str())
        }) {
            return Err(RcsMappingRefusal::SelfChatUnsupported);
        } else {
            return Err(RcsMappingRefusal::SelfChatMismatch);
        }
    } else if non_self.len() == 1 {
        let Some(participant) = canonical_identity(&non_self[0].identity) else {
            return Err(RcsMappingRefusal::InvalidIdentity);
        };
        if participant == own_identity {
            return Err(RcsMappingRefusal::SelfChatMismatch);
        }
        (RcsMappingClass::OneToOne, participant)
    } else {
        return Err(RcsMappingRefusal::ParticipantAmbiguous);
    };

    let digest = proof_digest(observation, class, &own_identity, &visible);
    Ok(VerifiedOneToOneObservation {
        class,
        participant,
        own_identity,
        digest,
    })
}

fn verify_with_plan(
    conn: &Connection,
    observation: &RcsMappingObservation,
    command: Option<&crate::MessagePayload>,
    now_ms: i64,
) -> Result<(RcsMappingOutcome, Option<SendAddressPlan>, bool), Error> {
    let verified = match verify_one_to_one_observation(observation, now_ms) {
        Ok(verified) => verified,
        Err(refusal) => return Ok((RcsMappingOutcome::Refused(refusal), None, false)),
    };
    let VerifiedOneToOneObservation {
        class,
        participant,
        own_identity,
        digest,
    } = verified;

    let google_conversation_id = &observation.google_conversation_id;
    let (destination, plan, retirable) = match command {
        Some(command) => command_conversation(
            conn,
            command,
            &participant,
            google_conversation_id,
            &observation.identity_region,
        )?,
        None => (
            resolved_conversation(resolve_identity_conversation(
                conn,
                &participant,
                google_conversation_id,
                Some(MappingAttestation {
                    identity_region: &observation.identity_region,
                    own_identity: &own_identity,
                }),
            )?),
            None,
            false,
        ),
    };
    let conversation_id = match destination {
        Ok(conversation_id) => conversation_id,
        Err(refusal) => return Ok((RcsMappingOutcome::Refused(refusal), None, retirable)),
    };
    if let Some(current_revision) = highest_revision(conn, conversation_id)?
        && observation.mapping_revision <= current_revision
    {
        return Ok((
            RcsMappingOutcome::Refused(RcsMappingRefusal::NonMonotonicRevision),
            None,
            false,
        ));
    }

    let proof = RcsMappingProof {
        canonical_participant: participant,
        identity_region: observation.identity_region.clone(),
        own_identity,
        digest,
    };
    Ok((
        RcsMappingOutcome::Mapped(RcsMapping {
            conversation_id,
            google_conversation_id: observation.google_conversation_id.clone(),
            class,
            proof_version: RCS_MAPPING_PROOF_VERSION,
            proof,
            mapping_revision: observation.mapping_revision,
            verified_at_ms: observation.observed_at_ms,
        }),
        plan,
        false,
    ))
}

pub(crate) fn canonical_recipient(identity: &str) -> Option<String> {
    let normalized = identity.trim();
    if normalized.is_empty() {
        return None;
    }
    if normalized.starts_with('+') {
        return parse(None, normalized)
            .ok()
            .filter(|number| number.is_valid())
            .map(|number| number.format().mode(Mode::E164).to_string());
    }
    Some(format!("raw:{normalized}"))
}

fn canonical_identity(identity: &str) -> Option<String> {
    canonical_recipient(identity)
}

/// Resolves up to `MAX_RCS_BOOTSTRAP_CANDIDATES` `(participant, google id)` pairs through the
/// number index. Results keep the input order; invalid identities resolve per candidate.
pub(crate) fn resolve_rcs_bootstrap_conversations(
    conn: &Connection,
    candidates: &[(&str, &str)],
) -> Result<Vec<RcsBootstrapResolution>, Error> {
    if candidates.len() > MAX_RCS_BOOTSTRAP_CANDIDATES {
        return Err(Error::InvalidRequest("too many bootstrap candidates"));
    }
    candidates
        .iter()
        .map(|(identity, google_conversation_id)| {
            let Some(identity) = canonical_identity(identity) else {
                return Ok(RcsBootstrapResolution::InvalidIdentity);
            };
            resolve_identity_conversation(conn, &identity, google_conversation_id, None)
        })
        .collect()
}

pub(crate) fn resolve_rcs_bootstrap_conversation(
    conn: &Connection,
    participant_identity: &str,
    google_conversation_id: &str,
) -> Result<RcsBootstrapResolution, Error> {
    resolve_rcs_bootstrap_conversations(conn, &[(participant_identity, google_conversation_id)])?
        .pop()
        .ok_or(Error::Database)
}

/// Lookback for new 1:1 conversations: no creation for activity older than this.
pub(crate) const RCS_CREATION_MAX_LOOKBACK_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// Initial replay meta keys, mirroring `initial_replay`. The read-only path must not call
/// `initial_replay::caught_up`, which advances the origin backfill.
const INITIAL_REPLAY_TARGET_META: &str = "initial_replay_target";
const ORIGIN_BACKFILL_COMPLETE_META: &str = "message_origin_backfill_complete";

/// The oldest activity a new 1:1 conversation may be created for. `None` before any link.
pub(crate) fn one_to_one_creation_floor_ms(
    conn: &Connection,
    gateway: crate::DeviceId,
    now_ms: i64,
) -> Result<Option<i64>, Error> {
    let Some(linked_since) = crate::rcs_capability::linked_since(conn, gateway)? else {
        return Ok(None);
    };
    Ok(Some(
        linked_since
            .saturating_sub(crate::rcs_receive::RCS_CLAIM_BACKFILL_WINDOW_MS)
            .max(now_ms.saturating_sub(RCS_CREATION_MAX_LOOKBACK_MS)),
    ))
}

/// The restore, decoder-recovery, and post-recovery seal gates. Reads only.
fn one_to_one_creation_base_ready(
    conn: &Connection,
    keys: &BTreeMap<u32, crate::EpochKeys>,
) -> Result<bool, Error> {
    Ok(!crate::restore_guarded(conn)?
        && !crate::decoder_recovery_pending_for(conn, keys)?
        && crate::post_recovery_seal_owed(conn)?.is_none())
}

/// Whether the link is caught up for creation, checked without any write.
pub(crate) fn one_to_one_creation_ready_read_only(
    conn: &Connection,
    keys: &BTreeMap<u32, crate::EpochKeys>,
) -> Result<bool, Error> {
    if !one_to_one_creation_base_ready(conn, keys)? {
        return Ok(false);
    }
    let Some(target) = crate::get_meta(conn, INITIAL_REPLAY_TARGET_META)? else {
        return Ok(false);
    };
    let target = target.parse::<u64>().map_err(|_| Error::Database)?;
    Ok(crate::receive_cursor(conn)? >= target
        && crate::get_meta(conn, ORIGIN_BACKFILL_COMPLETE_META)?.as_deref() == Some("1"))
}

/// As `one_to_one_creation_ready_read_only`, but advances the origin backfill. Call only inside
/// the creation transaction.
pub(crate) fn one_to_one_creation_ready_in_tx(
    tx: &Connection,
    keys: &BTreeMap<u32, crate::EpochKeys>,
) -> Result<bool, Error> {
    Ok(one_to_one_creation_base_ready(tx, keys)? && crate::initial_replay::caught_up(tx)?)
}

/// Read-only index of the one-to-one addresses that can anchor an international or national alias
/// of an E.164 identity. Built once per batch; it never drains the pending alias index.
struct ReadOnlyAliasIndex {
    vault_region: String,
    /// Canonical E.164 keys of `+` addresses on one-to-one threads whose text differs from the key.
    international_by_e164: BTreeSet<String>,
    /// Trimmed non-`+` addresses on one-to-one threads.
    non_plus_addresses: BTreeSet<String>,
}

impl ReadOnlyAliasIndex {
    fn load(conn: &Connection) -> Result<Self, Error> {
        let rows: Vec<(String, String)> = conn
            .prepare("SELECT address, conversation_id FROM addresses")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut polluted: BTreeMap<String, bool> = BTreeMap::new();
        let mut index = Self {
            vault_region: crate::conversation_match::identity_region(conn)?,
            international_by_e164: BTreeSet::new(),
            non_plus_addresses: BTreeSet::new(),
        };
        for (address, holder) in rows {
            let address = address.trim();
            if address.is_empty() {
                continue;
            }
            let is_polluted = match polluted.get(&holder) {
                Some(value) => *value,
                None => {
                    let value =
                        crate::rcs_group::is_polluted_group_holder(conn, crate::parse(&holder)?)?;
                    polluted.insert(holder.clone(), value);
                    value
                }
            };
            if is_polluted {
                continue;
            }
            if !address.contains('+') {
                index.non_plus_addresses.insert(address.to_owned());
            } else if let Some(canonical) = canonical_identity(address)
                && canonical != address
            {
                index.international_by_e164.insert(canonical);
            }
        }
        Ok(index)
    }

    /// Whether an alias of `e164_identity` sits on a one-to-one thread. Matches only refuse; the
    /// caller never binds or merges on this result.
    fn matches(&self, e164_identity: &str) -> bool {
        if self.international_by_e164.contains(e164_identity) {
            return true;
        }
        let Ok(number) = parse(None, e164_identity) else {
            return false;
        };
        let national = [
            number.format().mode(Mode::National).to_string(),
            number.national().to_string(),
        ];
        if national
            .iter()
            .any(|text| self.non_plus_addresses.contains(text))
        {
            return true;
        }
        let own_region: Option<String> = number.country().id().map(|id| id.as_ref().to_owned());
        let regions: Vec<&str> = std::iter::once(self.vault_region.as_str())
            .chain(own_region.as_deref())
            .collect();
        self.non_plus_addresses.iter().any(|address| {
            regions.iter().any(|region| {
                crate::conversation_match::canonical_address(address, Some(region)) == e164_identity
            })
        })
    }
}

/// Whether an international alias or a national-format key of `e164_identity` already sits on a
/// one-to-one thread, so the identity cannot be created without an ambiguous anchor. Reads only.
pub(crate) fn has_unanchored_national_alias(
    conn: &Connection,
    e164_identity: &str,
) -> Result<bool, Error> {
    Ok(ReadOnlyAliasIndex::load(conn)?.matches(e164_identity))
}

/// Whether the Google conversation has ever been mapped or holds retained message identities.
/// Counts invalidated 1:1 rows too, so a previously mapped Google thread cannot split across two
/// Peppy conversations.
fn google_conversation_claimed(
    conn: &Connection,
    google_conversation_id: &str,
) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_conversation_mappings WHERE google_conversation_id=?1)
         OR EXISTS(SELECT 1 FROM rcs_group_mapping WHERE google_conversation_id=?1)
         OR EXISTS(SELECT 1 FROM rcs_message_identities WHERE google_conversation_id=?1)",
        [google_conversation_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

/// Batch-wide inputs shared by every candidate, read once per batch.
struct BootstrapBatch {
    ready: bool,
    floor_ms: Option<i64>,
    own_addresses: BTreeSet<String>,
    confirmed_own: Option<String>,
    /// Built on the first `Missing` E.164 candidate that needs the national-alias guard.
    alias_index: std::cell::RefCell<Option<ReadOnlyAliasIndex>>,
}

impl BootstrapBatch {
    fn national_alias_matches(
        &self,
        conn: &Connection,
        e164_identity: &str,
    ) -> Result<bool, Error> {
        let mut slot = self.alias_index.borrow_mut();
        if slot.is_none() {
            *slot = Some(ReadOnlyAliasIndex::load(conn)?);
        }
        Ok(slot
            .as_ref()
            .is_some_and(|index| index.matches(e164_identity)))
    }
}

fn resolve_bootstrap_candidate(
    conn: &Connection,
    candidate: &RcsBootstrapCandidate<'_>,
    batch: &BootstrapBatch,
) -> Result<RcsBootstrapResolution, Error> {
    let Some(identity) = canonical_identity(candidate.participant_identity) else {
        return Ok(RcsBootstrapResolution::InvalidIdentity);
    };
    let base =
        resolve_identity_conversation(conn, &identity, candidate.google_conversation_id, None)?;
    if base != RcsBootstrapResolution::Missing {
        return Ok(base);
    }
    if !identity.starts_with('+')
        || canonical_e164(&identity).as_deref() != Some(identity.as_str())
        || !parse(None, &identity).is_ok_and(|number| number.is_valid())
        || batch.own_addresses.contains(&identity)
        || batch.confirmed_own.as_deref() == Some(identity.as_str())
    {
        return Ok(RcsBootstrapResolution::Missing);
    }
    if !candidate.google_conversation_id.is_empty()
        && google_conversation_claimed(conn, candidate.google_conversation_id)?
    {
        return Ok(RcsBootstrapResolution::AlreadyMappedElsewhere);
    }
    if let (true, Some(floor_ms)) = (batch.ready, batch.floor_ms) {
        let activity_ms = candidate
            .last_message_ms
            .into_iter()
            .chain(candidate.live_trigger_sent_at_ms)
            .max()
            .unwrap_or(0);
        if activity_ms <= floor_ms {
            return Ok(RcsBootstrapResolution::Dormant);
        }
    }
    if batch.national_alias_matches(conn, &identity)? {
        return Ok(RcsBootstrapResolution::Unanchored);
    }
    Ok(if batch.ready && batch.floor_ms.is_some() {
        RcsBootstrapResolution::Create
    } else {
        RcsBootstrapResolution::Deferred
    })
}

/// Read-only resolution of up to `MAX_RCS_BOOTSTRAP_CANDIDATES` candidates. Writes nothing.
pub(crate) fn resolve_rcs_bootstrap_candidates(
    conn: &Connection,
    keys: &BTreeMap<u32, crate::EpochKeys>,
    gateway: crate::DeviceId,
    candidates: &[RcsBootstrapCandidate<'_>],
    now_ms: i64,
) -> Result<Vec<RcsBootstrapResolution>, Error> {
    if candidates.len() > MAX_RCS_BOOTSTRAP_CANDIDATES {
        return Err(Error::InvalidRequest("too many bootstrap candidates"));
    }
    let batch = BootstrapBatch {
        ready: one_to_one_creation_ready_read_only(conn, keys)?,
        floor_ms: one_to_one_creation_floor_ms(conn, gateway, now_ms)?,
        own_addresses: crate::rcs_group::own_addresses(conn)?,
        confirmed_own: confirmed_own_identity(conn)?,
        alias_index: std::cell::RefCell::new(None),
    };
    candidates
        .iter()
        .map(|candidate| resolve_bootstrap_candidate(conn, candidate, &batch))
        .collect()
}

/// Why a 1:1 mapping could not be created. `AlreadyResolved` means the thread already resolves,
/// so the caller follows the ordinary resolved path instead.
pub(crate) enum CreatedMappingStop {
    Refused(RcsMappingRefusal),
    AlreadyResolved(ConversationId),
}

/// Verifies and stores the first 1:1 mapping of a new conversation, inside the caller's
/// transaction. A refusal stores nothing; the caller drops the transaction, which discards the
/// context advance too.
pub(crate) fn verify_and_store_created_one_to_one(
    tx: &Connection,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<Result<RcsMapping, CreatedMappingStop>, Error> {
    if observation.mapping_revision != 1 {
        return Ok(Err(CreatedMappingStop::Refused(
            RcsMappingRefusal::NonMonotonicRevision,
        )));
    }
    if let Some(refusal) = advance_context(tx, observation, now_ms)? {
        return Ok(Err(CreatedMappingStop::Refused(refusal)));
    }
    let verified = match verify_one_to_one_observation(observation, now_ms) {
        Ok(verified) => verified,
        Err(refusal) => return Ok(Err(CreatedMappingStop::Refused(refusal))),
    };
    let VerifiedOneToOneObservation {
        class,
        participant,
        own_identity,
        digest,
    } = verified;
    if !participant.starts_with('+')
        || canonical_e164(&participant).as_deref() != Some(participant.as_str())
    {
        return Ok(Err(CreatedMappingStop::Refused(
            RcsMappingRefusal::InvalidIdentity,
        )));
    }
    if crate::rcs_group::own_addresses(tx)?.contains(&participant) {
        return Ok(Err(CreatedMappingStop::Refused(
            RcsMappingRefusal::SelfChatMismatch,
        )));
    }
    let attestation = MappingAttestation {
        identity_region: &observation.identity_region,
        own_identity: &own_identity,
    };
    match resolve_identity_conversation(
        tx,
        &participant,
        &observation.google_conversation_id,
        Some(attestation),
    )? {
        RcsBootstrapResolution::Resolved { conversation_id } => {
            return Ok(Err(CreatedMappingStop::AlreadyResolved(conversation_id)));
        }
        RcsBootstrapResolution::Missing => {}
        other => {
            return Ok(Err(CreatedMappingStop::Refused(
                resolved_conversation(other).unwrap_err(),
            )));
        }
    }
    if has_unanchored_national_alias(tx, &participant)? {
        return Ok(Err(CreatedMappingStop::Refused(
            RcsMappingRefusal::PeppyConversationMissing,
        )));
    }
    if google_conversation_claimed(tx, &observation.google_conversation_id)? {
        return Ok(Err(CreatedMappingStop::Refused(
            RcsMappingRefusal::MappingConflict,
        )));
    }
    let mapping = RcsMapping {
        conversation_id: ConversationId::new(),
        google_conversation_id: observation.google_conversation_id.clone(),
        class,
        proof_version: RCS_MAPPING_PROOF_VERSION,
        proof: RcsMappingProof {
            canonical_participant: participant,
            identity_region: observation.identity_region.clone(),
            own_identity,
            digest,
        },
        mapping_revision: 1,
        verified_at_ms: observation.observed_at_ms,
    };
    put(tx, &mapping)?;
    crate::set_meta(
        tx,
        &format!(
            "conversation_counterpart_region:{}",
            mapping.conversation_id
        ),
        &observation.identity_region,
    )?;
    record_receive_guard(tx, &mapping)?;
    Ok(Ok(mapping))
}

fn resolved_conversation(
    resolution: RcsBootstrapResolution,
) -> Result<ConversationId, RcsMappingRefusal> {
    match resolution {
        RcsBootstrapResolution::Resolved { conversation_id } => Ok(conversation_id),
        RcsBootstrapResolution::Missing
        | RcsBootstrapResolution::Unanchored
        | RcsBootstrapResolution::Create
        | RcsBootstrapResolution::Dormant
        | RcsBootstrapResolution::Deferred => Err(RcsMappingRefusal::PeppyConversationMissing),
        RcsBootstrapResolution::Ambiguous => Err(RcsMappingRefusal::PeppyConversationAmbiguous),
        RcsBootstrapResolution::Uncertain => Err(RcsMappingRefusal::PeppyConversationUncertain),
        RcsBootstrapResolution::InvalidIdentity => Err(RcsMappingRefusal::InvalidIdentity),
        RcsBootstrapResolution::AlreadyMappedElsewhere => Err(RcsMappingRefusal::MappingConflict),
    }
}

type CommandConversationOutcome = (
    Result<ConversationId, RcsMappingRefusal>,
    Option<SendAddressPlan>,
    bool,
);

/// The destination of a send: the command's own conversation. The command must be addressed to
/// exactly the chat's participant. An index mismatch requires independent thread proof.
fn command_conversation(
    conn: &Connection,
    command: &crate::MessagePayload,
    participant: &str,
    google_conversation_id: &str,
    region: &str,
) -> Result<CommandConversationOutcome, Error> {
    let [recipient] = command.recipients.as_slice() else {
        return Ok((Err(RcsMappingRefusal::RecipientMismatch), None, false));
    };
    if canonical_recipient(recipient).as_deref() != Some(participant) {
        return Ok((Err(RcsMappingRefusal::RecipientMismatch), None, false));
    }
    let conversation_id = command.record.conversation_id;
    let indexed = indexed_conversation(conn, participant)?;
    let plan = plan_send_addresses(conn, command, participant, region)?;
    let holders = plan.holders(conversation_id);
    if indexed == Some(conversation_id)
        && mapped_elsewhere(conn, conversation_id, google_conversation_id)?
    {
        return Ok((Err(RcsMappingRefusal::MappingConflict), None, false));
    }
    if indexed == Some(conversation_id) && holders.is_empty() {
        return Ok((Ok(conversation_id), Some(plan), false));
    }
    let mut merging = merge_pending(conn, conversation_id)?;
    let mut link_blockers = Vec::new();
    for &holder in &holders {
        if merge_pending(conn, holder)? {
            merging = true;
        }
        if has_link_authority(conn, holder)? {
            link_blockers.push(holder);
        }
    }
    let survivor_mismatch =
        crate::conversation_merge::survivor(conn, conversation_id)? != conversation_id;
    let google_other: Option<String> = conn
        .query_row(
            "SELECT peppy_conversation_id FROM rcs_conversation_mappings WHERE google_conversation_id=? AND peppy_conversation_id<>? AND invalidated_at_ms IS NULL LIMIT 1",
            params![google_conversation_id, conversation_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if merging || !link_blockers.is_empty() || survivor_mismatch || google_other.is_some() {
        let terminal = if merging {
            false
        } else if !link_blockers.is_empty() {
            let mut cannot_converge = true;
            for holder in link_blockers {
                if !crate::conversation_merge::threads_cannot_converge_to_command(
                    conn,
                    conversation_id,
                    holder,
                )? {
                    cannot_converge = false;
                    break;
                }
            }
            cannot_converge
        } else if survivor_mismatch {
            indexed
                .map(|idx| {
                    crate::conversation_merge::threads_cannot_converge_to_command(
                        conn,
                        conversation_id,
                        idx,
                    )
                })
                .transpose()?
                .unwrap_or(false)
        } else if let Some(other) = google_other {
            let other = crate::parse(&other)?;
            !merge_pending(conn, other)?
                && crate::conversation_merge::threads_cannot_converge_to_command(
                    conn,
                    conversation_id,
                    other,
                )?
        } else {
            false
        };
        return Ok((
            Err(RcsMappingRefusal::PeppyConversationAmbiguous),
            None,
            terminal,
        ));
    }
    if has_other_active_mapping(conn, conversation_id, google_conversation_id)? {
        return Ok((Err(RcsMappingRefusal::MappingConflict), None, false));
    }
    if crate::rcs_group::is_group_conversation(conn, conversation_id)?
        || !matches!(
            indexed_thread(conn, conversation_id, participant)?,
            IndexedThread::OneToOne
        )
        || !crate::rcs_target::conversation_exclusively_matches_participant(
            conn,
            conversation_id,
            index_key(participant),
            Some(region),
        )
    {
        let refusal = if indexed.is_some() {
            RcsMappingRefusal::PeppyConversationAmbiguous
        } else {
            RcsMappingRefusal::PeppyConversationMissing
        };
        let terminal = refusal == RcsMappingRefusal::PeppyConversationAmbiguous
            && indexed
                .map(|idx| {
                    crate::conversation_merge::threads_cannot_converge_to_command(
                        conn,
                        conversation_id,
                        idx,
                    )
                })
                .transpose()?
                .unwrap_or(false);
        return Ok((Err(refusal), None, terminal));
    }
    Ok((Ok(conversation_id), Some(plan), false))
}

const ADDRESS_INTL_ALIAS_SEEDED_META: &str = "address_international_aliases_v1";

/// Installs the derived international-alias index and keeps it synchronized with `addresses`.
pub(crate) fn initialize_address_aliases(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS address_international_aliases(
           address TEXT PRIMARY KEY NOT NULL,
           canonical_e164 TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS address_international_aliases_by_e164
           ON address_international_aliases(canonical_e164);
         CREATE TABLE IF NOT EXISTS address_international_pending(
           address TEXT PRIMARY KEY NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS addresses_intl_alias_insert AFTER INSERT ON addresses
         WHEN NEW.address LIKE '%+%'
         BEGIN
           INSERT OR IGNORE INTO address_international_pending(address) VALUES(NEW.address);
         END;
         CREATE TRIGGER IF NOT EXISTS addresses_intl_alias_update AFTER UPDATE OF address ON addresses
         BEGIN
           DELETE FROM address_international_aliases WHERE address=OLD.address;
           DELETE FROM address_international_pending WHERE address=OLD.address;
           INSERT OR IGNORE INTO address_international_pending(address)
           SELECT NEW.address WHERE NEW.address LIKE '%+%';
         END;
         CREATE TRIGGER IF NOT EXISTS addresses_intl_alias_delete AFTER DELETE ON addresses
         BEGIN
           DELETE FROM address_international_aliases WHERE address=OLD.address;
           DELETE FROM address_international_pending WHERE address=OLD.address;
         END;",
    )?;
    if crate::get_meta(conn, ADDRESS_INTL_ALIAS_SEEDED_META)?.as_deref() != Some("1") {
        conn.execute(
            "INSERT OR IGNORE INTO address_international_pending(address) SELECT address FROM addresses WHERE address LIKE '%+%'",
            [],
        )?;
        crate::set_meta(conn, ADDRESS_INTL_ALIAS_SEEDED_META, "1")?;
    }
    drain_pending_international_aliases(conn)?;
    Ok(())
}

fn drain_pending_international_aliases(conn: &Connection) -> Result<(), Error> {
    if !crate::conversation_match::table_exists(conn, "address_international_aliases")? {
        return Ok(());
    }
    let pending: Vec<String> = conn
        .prepare("SELECT address FROM address_international_pending")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    if pending.is_empty() {
        return Ok(());
    }
    for address in pending {
        match canonical_identity(&address).filter(|id| id.starts_with('+')) {
            Some(canonical) => {
                conn.execute(
                    "INSERT INTO address_international_aliases(address,canonical_e164) VALUES(?1,?2)
                     ON CONFLICT(address) DO UPDATE SET canonical_e164=excluded.canonical_e164",
                    params![address, canonical],
                )?;
            }
            None => {
                conn.execute(
                    "DELETE FROM address_international_aliases WHERE address=?",
                    [&address],
                )?;
            }
        }
        conn.execute(
            "DELETE FROM address_international_pending WHERE address=?",
            [&address],
        )?;
    }
    Ok(())
}

fn indexed_international_aliases(
    conn: &Connection,
    participant: &str,
) -> Result<Vec<String>, Error> {
    if crate::conversation_match::table_exists(conn, "address_international_aliases")? {
        drain_pending_international_aliases(conn)?;
        return conn
            .prepare("SELECT address FROM address_international_aliases WHERE canonical_e164=?")?
            .query_map([participant], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into);
    }
    let mut matched = Vec::new();
    let mut statement = conn.prepare("SELECT address FROM addresses WHERE address LIKE '%+%'")?;
    for address in statement.query_map([], |row| row.get::<_, String>(0))? {
        let address = address?;
        if canonical_identity(&address).as_deref() == Some(participant) {
            matched.push(address);
        }
    }
    Ok(matched)
}

pub(crate) fn merge_pending(conn: &Connection, id: ConversationId) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merge_jobs WHERE source_id=?1 OR target_id=?1)",
        [id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub(crate) fn has_link_authority(conn: &Connection, id: ConversationId) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_conversation_mappings WHERE peppy_conversation_id=?1)
          OR EXISTS(SELECT 1 FROM rcs_lane_ownership WHERE conversation_id=?1)
          OR EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?1)
          OR EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?1 AND eligibility='eligible')
          OR EXISTS(SELECT 1 FROM rcs_mirror_ids WHERE conversation_id=?1 AND source='link')
          OR EXISTS(SELECT 1 FROM metadata WHERE k=('conversation_rcs_reported:'||?1))",
        [id.to_string()], |row| row.get(0),
    ).map_err(Into::into)
}

struct SendAddressPlan {
    addresses: Vec<(String, Option<ConversationId>)>,
}

impl SendAddressPlan {
    fn holders(&self, conversation_id: ConversationId) -> BTreeSet<ConversationId> {
        self.addresses
            .iter()
            .filter_map(|(_, holder)| *holder)
            .filter(|holder| *holder != conversation_id)
            .collect()
    }
}

fn plan_send_addresses(
    conn: &Connection,
    command: &crate::MessagePayload,
    participant: &str,
    region: &str,
) -> Result<SendAddressPlan, Error> {
    let conversation_id = command.record.conversation_id;
    let recipient = &command.recipients[0];
    let mut observed = BTreeSet::from([
        index_key(participant).to_owned(),
        recipient.clone(),
        recipient.trim().to_owned(),
    ]);
    let mut statement = conn.prepare(
        "SELECT payload FROM messages WHERE conversation_id=?1 OR effective_conversation_id=?1",
    )?;
    let rows = statement.query_map([conversation_id.to_string()], |row| row.get::<_, String>(0))?;
    for row in rows {
        let payload: crate::MessagePayload = crate::decode(row?.as_bytes())?;
        observed.extend(payload.sender_address);
        observed.extend(payload.recipients);
    }
    let mut candidates = observed.clone();
    if participant.starts_with('+') {
        candidates.extend(indexed_international_aliases(conn, participant)?);
        if !region.is_empty()
            && let Ok(number) = parse(None, participant)
        {
            candidates.insert(number.format().mode(Mode::National).to_string());
            candidates.insert(number.national().to_string());
        }
    }
    let mut examined_holders = BTreeSet::new();
    let mut addresses = std::collections::BTreeMap::new();
    while let Some(address) = candidates.pop_first() {
        if addresses.contains_key(&address) {
            continue;
        }
        let exact = canonical_identity(&address).as_deref() == Some(participant);
        let national = participant.starts_with('+')
            && !region.is_empty()
            && !address.trim().starts_with('+')
            && crate::conversation_match::canonical_address(&address, Some(region)) == participant;
        if !exact && !national {
            continue;
        }
        let holder: Option<String> = conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [&address],
                |row| row.get(0),
            )
            .optional()?;
        let holder: Option<ConversationId> = holder.map(|id| crate::parse(&id)).transpose()?;
        if national && holder.is_none() && !observed.contains(&address) {
            continue;
        }
        if national
            && let Some(holder) = holder
            && holder != conversation_id
            && crate::get_meta(conn, &format!("conversation_counterpart_region:{holder}"))?
                .as_deref()
                != Some(region)
        {
            continue;
        }
        if let Some(holder) = holder
            && examined_holders.insert(holder)
        {
            let mut statement =
                conn.prepare("SELECT address FROM addresses WHERE conversation_id=?")?;
            let rows = statement.query_map([holder.to_string()], |row| row.get::<_, String>(0))?;
            for row in rows {
                candidates.insert(row?);
            }
        }
        addresses.insert(address, holder);
    }
    Ok(SendAddressPlan {
        addresses: addresses.into_iter().collect(),
    })
}

fn mapped_elsewhere(
    conn: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: &str,
) -> Result<bool, Error> {
    Ok(
        has_other_active_mapping(conn, conversation_id, google_conversation_id)?
            || has_google_mapping_for_other_conversation(
                conn,
                conversation_id,
                google_conversation_id,
            )?,
    )
}

#[derive(Clone, Copy)]
struct MappingAttestation<'a> {
    identity_region: &'a str,
    own_identity: &'a str,
}

/// The one rule shared by bootstrap resolution and mapping verification: a canonical identity
/// resolves to the thread the number index holds for it, when that thread carries no one else.
fn resolve_identity_conversation(
    conn: &Connection,
    identity: &str,
    google_conversation_id: &str,
    attestation: Option<MappingAttestation<'_>>,
) -> Result<RcsBootstrapResolution, Error> {
    let Some(conversation_id) = indexed_conversation(conn, identity)? else {
        return Ok(RcsBootstrapResolution::Missing);
    };
    match indexed_thread(conn, conversation_id, identity)? {
        IndexedThread::OneToOne => {}
        IndexedThread::Unanchored { national_sms } => {
            if !national_thread_anchored(
                conn,
                conversation_id,
                identity,
                national_sms,
                attestation,
            )? {
                return Ok(RcsBootstrapResolution::Unanchored);
            }
        }
        IndexedThread::HoldsOthers => return Ok(RcsBootstrapResolution::Uncertain),
    }
    if mapped_elsewhere(conn, conversation_id, google_conversation_id)? {
        return Ok(RcsBootstrapResolution::AlreadyMappedElsewhere);
    }
    Ok(RcsBootstrapResolution::Resolved { conversation_id })
}

fn national_thread_anchored(
    conn: &Connection,
    conversation_id: ConversationId,
    identity: &str,
    national_sms: bool,
    attestation: Option<MappingAttestation<'_>>,
) -> Result<bool, Error> {
    if !national_sms
        || !(identity.starts_with('+') && canonical_e164(identity).as_deref() == Some(identity))
    {
        return Ok(false);
    }
    let Ok(Some(region)) = crate::rcs_target::resolved_region(conn) else {
        return Ok(false);
    };
    if crate::get_meta(
        conn,
        &format!("conversation_counterpart_region:{conversation_id}"),
    )?
    .as_deref()
        != Some(region.as_str())
    {
        return Ok(false);
    }
    if !crate::rcs_target::conversation_exclusively_matches_participant(
        conn,
        conversation_id,
        index_key(identity),
        Some(&region),
    ) {
        return Ok(false);
    }
    if let Some(attestation) = attestation
        && (attestation.identity_region != region
            || !own_number_recanonicalizes_under_region(attestation.own_identity, &region))
    {
        return Ok(false);
    }
    Ok(true)
}

fn own_number_recanonicalizes_under_region(own_identity: &str, region: &str) -> bool {
    let Ok(own) = parse(None, own_identity) else {
        return false;
    };
    let national = own.format().mode(Mode::National).to_string();
    !national.trim().starts_with('+')
        && crate::conversation_match::canonical_address(&national, Some(region)) == own_identity
}

fn canonical_e164(identity: &str) -> Option<String> {
    let identity = canonical_identity(identity)?;
    identity.starts_with('+').then_some(identity)
}

pub(crate) fn native_attestation_is_current(
    observation: &RcsMappingObservation,
    now_ms: i64,
    own_identity: &str,
) -> bool {
    let evidence = &observation.native_evidence;
    let binding = &observation.carrier_binding;
    let outgoing = &observation.outgoing;
    let fresh = |observed_at_ms| {
        now_ms
            .checked_sub(observed_at_ms)
            .is_some_and(|age| (0..=RCS_MAPPING_FRESHNESS_MS).contains(&age))
    };
    !evidence.lifetime.runtime_id.is_empty()
        && observation.link_generation > 0
        && observation.session_generation > 0
        && observation.context_revision > 0
        && evidence.lifetime.run_generation > 0
        && evidence.lifetime.link_generation == observation.link_generation
        && evidence.lifetime.session_generation == observation.session_generation
        && evidence.lifetime.context_revision == observation.context_revision
        && !evidence.lookup_id.is_empty()
        && evidence.settings_revision > 0
        && evidence.settings_stream_epoch > 0
        && evidence.settings_provenance == NativeSettingsProvenance::CurrentEvent
        && evidence.settings_observed_at_ms > 0
        && evidence.settings_observed_at_ms <= evidence.settings_validated_at_ms
        && fresh(evidence.settings_validated_at_ms)
        && fresh(evidence.conversation_observed_at_ms)
        && binding.carrier_route_id == observation.selected_sim_id
        && binding.carrier_route_id
            == format!("android-subscription-{}", binding.android_subscription_id)
        && binding.is_current_default_sms
        && binding.route_context_revision == observation.context_revision
        && fresh(binding.route_observed_at_ms)
        && !binding.same_handset_evidence_id.is_empty()
        && canonical_e164(&binding.own_number_raw).as_deref() == Some(own_identity)
        && !outgoing.outgoing_id.is_empty()
        && !outgoing.sim_participant_id.is_empty()
}

pub(crate) fn native_observation_is_current(
    observation: &RcsMappingObservation,
    now_ms: i64,
    own_identity: &str,
) -> bool {
    native_settings_are_current(observation, now_ms, own_identity)
        && observation.native_evidence.lookup_complete
        && observation.native_evidence.google_candidate_count == 1
        && observation.native_evidence.google_candidate_count == observation.google_candidate_count
}

/// Route authority requires verified native settings even when the target lookup found no match.
fn native_settings_are_current(
    observation: &RcsMappingObservation,
    now_ms: i64,
    own_identity: &str,
) -> bool {
    let evidence = &observation.native_evidence;
    let outgoing = &observation.outgoing;
    let joined_cards = evidence
        .current_settings_sims
        .iter()
        .filter(|sim| sim.sim_participant_id == outgoing.outgoing_id)
        .collect::<Vec<_>>();
    let [selected_card] = joined_cards.as_slice() else {
        return false;
    };
    native_attestation_is_current(observation, now_ms, own_identity)
        && evidence.settings_currentness == NativeSettingsCurrentness::ContinuousVerifiedFeed
        && outgoing.sim_participant_id == outgoing.outgoing_id
        && canonical_e164(&outgoing.own_identity_raw).as_deref() == Some(own_identity)
        && outgoing.rcs_chats_enabled
        && selected_card.outgoing_id == outgoing.outgoing_id
        && selected_card.rcs_chats_enabled
        && selected_card.sim_payload == outgoing.sim_payload
        && canonical_e164(&selected_card.own_identity_raw).as_deref() == Some(own_identity)
        && evidence
            .current_settings_sims
            .iter()
            .filter(|sim| canonical_e164(&sim.own_identity_raw).as_deref() == Some(own_identity))
            .count()
            == 1
}

pub(crate) fn is_fresh(now_ms: i64, observed_at_ms: i64) -> bool {
    now_ms
        .checked_sub(observed_at_ms)
        .is_some_and(|age| (0..=RCS_MAPPING_FRESHNESS_MS).contains(&age))
}

fn validated_visible_participants(
    observation: &RcsMappingObservation,
) -> Result<Vec<&RcsParticipantObservation>, RcsMappingRefusal> {
    let visible = observation
        .participants
        .iter()
        .filter(|participant| participant.is_visible)
        .collect::<Vec<_>>();
    if visible.iter().any(|participant| {
        participant.identity.trim().is_empty()
            || participant.google_participant_id.trim().is_empty()
            || canonical_identity(&participant.identity).is_none()
    }) {
        return Err(RcsMappingRefusal::InvalidIdentity);
    }
    (!visible.is_empty())
        .then_some(visible)
        .ok_or(RcsMappingRefusal::ParticipantAmbiguous)
}

/// A canonical identity as the number index spells it.
fn index_key(identity: &str) -> &str {
    identity.strip_prefix("raw:").unwrap_or(identity)
}

/// The conversation the number index holds for a canonical identity. The index is written from
/// messages that name one counterpart and never from a captured MMS, whose address list also
/// carries the phone's own number.
pub(crate) fn indexed_conversation(
    conn: &Connection,
    identity: &str,
) -> Result<Option<ConversationId>, Error> {
    conn.query_row(
        "SELECT conversation_id FROM addresses WHERE address=?",
        [index_key(identity)],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|conversation_id| crate::parse(&conversation_id).map_err(|_| Error::Database))
    .transpose()
}

/// What the indexed thread's own messages say about it being `identity`'s conversation.
enum IndexedThread {
    /// Names the identity exactly and carries no one else.
    OneToOne,
    /// No message names the identity exactly: the index entry came from an inferred country code.
    Unanchored { national_sms: bool },
    /// Also carries a group or a mass text.
    HoldsOthers,
}

fn indexed_thread(
    conn: &Connection,
    conversation_id: ConversationId,
    identity: &str,
) -> Result<IndexedThread, Error> {
    if !crate::rcs_group::roster(conn, conversation_id)?.is_empty() {
        return Ok(IndexedThread::HoldsOthers);
    }
    let mut region = None;
    let mut own_addresses = crate::conversation_match::OwnAddressCache::new();
    let mut anchored = false;
    let mut national_sms = false;
    let has_effective_id: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages') WHERE name='effective_conversation_id')",
        [],
        |row| row.get(0),
    )?;
    let sql = if has_effective_id {
        "SELECT payload FROM messages WHERE conversation_id=?1
         UNION ALL
         SELECT payload FROM messages WHERE effective_conversation_id=?1 AND conversation_id<>?1"
    } else {
        "SELECT payload FROM messages WHERE conversation_id=?1"
    };
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([conversation_id.to_string()], |row| row.get::<_, String>(0))?;
    for row in rows {
        let payload: crate::MessagePayload = crate::decode(row?.as_bytes())?;
        let sender = (payload.direction == crate::Direction::Incoming)
            .then_some(payload.sender_address.as_ref())
            .flatten();
        let mut others = BTreeSet::new();
        let mut names_identity_exactly = false;
        let mut names_identity_nationally = false;
        for address in payload.recipients.iter().chain(sender) {
            if canonical_identity(address).as_deref() == Some(identity) {
                names_identity_exactly = true;
                continue;
            }
            let region = match &region {
                Some(region) => region,
                None => region.insert(crate::conversation_match::identity_region(conn)?),
            };
            let canonical =
                |address: &str| crate::conversation_match::canonical_address(address, Some(region));
            // The same number written without its country code is still the contact.
            if canonical(address) != canonical(index_key(identity)) {
                others.insert((sender == Some(address), canonical(address)));
            } else if !address.trim().starts_with('+') {
                names_identity_nationally = true;
            }
        }
        if !others.is_empty()
            && !only_own_number_remains(
                conn,
                &payload,
                &others,
                region.as_deref().unwrap_or_default(),
                &mut own_addresses,
            )?
        {
            return Ok(IndexedThread::HoldsOthers);
        }
        anchored |= names_identity_exactly && payload.mms_context.is_none();
        national_sms |= names_identity_nationally
            && payload.mms_context.is_none()
            && payload.transport != crate::Transport::Mms;
    }
    Ok(if anchored {
        IndexedThread::OneToOne
    } else {
        IndexedThread::Unanchored { national_sms }
    })
}

/// `others` are a message's addresses that are not the thread's contact, each flagged when it is
/// the sender. A received MMS lists the phone's own number as a recipient: only the number
/// recorded for that message's SIM is accepted as such. Anything else is a third party.
fn only_own_number_remains(
    conn: &Connection,
    payload: &crate::MessagePayload,
    others: &BTreeSet<(bool, String)>,
    region: &str,
    own_addresses: &mut crate::conversation_match::OwnAddressCache,
) -> Result<bool, Error> {
    let Some(context) = payload
        .mms_context
        .as_ref()
        .filter(|_| payload.direction == crate::Direction::Incoming)
    else {
        return Ok(false);
    };
    let Some(own) = crate::conversation_match::cached_own_address(
        conn,
        &payload.source_device_id,
        &context.subscription_id,
        own_addresses,
    )?
    else {
        return Ok(false);
    };
    let own = crate::conversation_match::canonical_address(&own, Some(region));
    Ok(others
        .iter()
        .all(|(is_sender, address)| !is_sender && *address == own))
}

fn highest_revision(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<u64>, Error> {
    conn.query_row(
        "SELECT MAX(mapping_revision) FROM rcs_mapping_proofs WHERE peppy_conversation_id=?",
        [conversation_id.to_string()],
        |row| row.get::<_, Option<u64>>(0),
    )
    .map_err(Into::into)
}

fn has_other_active_mapping(
    conn: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: &str,
) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_conversation_mappings WHERE peppy_conversation_id=? AND google_conversation_id<>? AND invalidated_at_ms IS NULL)",
        params![conversation_id.to_string(), google_conversation_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn has_google_mapping_for_other_conversation(
    conn: &Connection,
    conversation_id: ConversationId,
    google_conversation_id: &str,
) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_conversation_mappings WHERE google_conversation_id=? AND peppy_conversation_id<>? AND invalidated_at_ms IS NULL)",
        params![google_conversation_id, conversation_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn proof_digest(
    observation: &RcsMappingObservation,
    class: RcsMappingClass,
    own_identity: &str,
    participants: &[&RcsParticipantObservation],
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"peppy/rcs-mapping-proof/v2\0");
    for value in [
        &observation.google_conversation_id,
        &observation.status,
        &observation.selected_sim_id,
        &observation.identity_region,
        &observation.carrier_binding.carrier_route_id,
        &observation.carrier_binding.own_number_raw,
        &observation.carrier_binding.same_handset_evidence_id,
        &observation.outgoing.outgoing_id,
        &observation.outgoing.sim_participant_id,
        &observation.outgoing.own_identity_raw,
    ] {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    }
    digest.update((own_identity.len() as u64).to_be_bytes());
    digest.update(own_identity.as_bytes());
    digest.update([
        class as u8,
        observation.conversation_type as u8,
        observation.send_mode as u8,
    ]);
    digest.update([
        u8::from(observation.read_only),
        u8::from(observation.default_outgoing),
    ]);
    digest.update(observation.link_generation.to_be_bytes());
    digest.update(observation.session_generation.to_be_bytes());
    digest.update(observation.context_revision.to_be_bytes());
    digest.update(observation.canonicalizer_revision.to_be_bytes());
    digest.update(observation.mapping_revision.to_be_bytes());
    digest.update(
        observation
            .carrier_binding
            .android_subscription_id
            .to_be_bytes(),
    );
    digest.update(
        observation
            .carrier_binding
            .route_context_revision
            .to_be_bytes(),
    );
    digest.update([
        u8::from(observation.carrier_binding.is_current_default_sms),
        u8::from(observation.outgoing.rcs_chats_enabled),
    ]);
    digest.update(observation.outgoing.sim_payload.two.to_be_bytes());
    digest.update(observation.outgoing.sim_payload.sim_number.to_be_bytes());
    let mut participants = participants
        .iter()
        .filter_map(|participant| {
            canonical_identity(&participant.identity).map(|identity| {
                (
                    participant.is_visible,
                    participant.is_me,
                    participant.identifier_type,
                    participant.google_participant_id.as_str(),
                    identity,
                )
            })
        })
        .collect::<Vec<_>>();
    participants.sort_unstable();
    for (is_visible, is_me, identifier_type, google_participant_id, identity) in participants {
        digest.update([u8::from(is_visible), u8::from(is_me)]);
        digest.update(identifier_type.to_be_bytes());
        digest.update((google_participant_id.len() as u64).to_be_bytes());
        digest.update(google_participant_id.as_bytes());
        digest.update((identity.len() as u64).to_be_bytes());
        digest.update(identity.as_bytes());
    }
    digest.finalize().into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextUpdate {
    Unchanged,
    Changed,
    Retired,
    Advanced,
}

const RCS_CONTEXT_KEY: &str = "rcs_mapping_context_v1";
const RCS_ACCEPTED_CARRIER_ROUTE_KEY: &str = "rcs_accepted_carrier_route_v1";
const RCS_LINK_LIFECYCLE_KEY: &str = "rcs_link_lifecycle_v1";
const RCS_LINK_LIFECYCLE_OBSERVED_AT_KEY: &str = "rcs_link_lifecycle_observed_at_ms_v1";
const RCS_LINK_LIFECYCLE_GENERATION_KEY: &str = "rcs_link_lifecycle_generation_v1";
const RCS_PRIOR_LINK_KEY: &str = "rcs_prior_link_v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordedLinkLifecycle {
    pub state: RcsCapabilityState,
    pub observed_at_ms: Option<i64>,
    pub generation: u64,
}

pub(crate) type OptionalRcsContextTuple = Option<(u64, u64, u64)>;

pub(crate) fn next_rcs_context_tuple(
    conn: &Connection,
    go_runtime_id: &str,
    go_run_generation: u64,
    go_stream_epoch: u64,
    go_pairing_evidence_id: &str,
) -> Result<RcsContextTuple, Error> {
    let stored = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| serde_json::from_str::<RcsContext>(&value).map_err(|_| Error::Database))
        .transpose()?;
    let tuple = match stored {
        None => RcsContextTuple {
            link_generation: 1,
            session_generation: 1,
            context_revision: 1,
        },
        Some(stored) if stored.go_pairing_evidence_id != go_pairing_evidence_id => {
            RcsContextTuple {
                link_generation: next_context_component(stored.link_generation)?,
                session_generation: 1,
                context_revision: 1,
            }
        }
        Some(stored)
            if stored.go_runtime_id != go_runtime_id
                || stored.go_run_generation != go_run_generation
                || stored.go_stream_epoch != go_stream_epoch =>
        {
            RcsContextTuple {
                link_generation: stored.link_generation,
                session_generation: next_context_component(stored.session_generation)?,
                context_revision: 1,
            }
        }
        Some(stored) => RcsContextTuple {
            link_generation: stored.link_generation,
            session_generation: stored.session_generation,
            context_revision: next_context_component(stored.context_revision)?,
        },
    };
    ensure_sqlite_context_tuple(tuple)?;
    Ok(tuple)
}

pub(crate) fn next_rcs_mapping_revision(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<u64, Error> {
    let maximum: Option<i64> = conn.query_row(
        "SELECT MAX(mapping_revision) FROM (
            SELECT mapping_revision FROM rcs_conversation_mappings WHERE peppy_conversation_id=?
            UNION ALL
            SELECT mapping_revision FROM rcs_mapping_proofs WHERE peppy_conversation_id=?
        )",
        [conversation_id.to_string(), conversation_id.to_string()],
        |row| row.get(0),
    )?;
    maximum
        .map(|revision| {
            u64::try_from(revision)
                .ok()
                .and_then(|revision| revision.checked_add(1))
                .filter(|revision| *revision <= i64::MAX as u64)
                .ok_or(Error::InvalidRequest("RCS mapping revision exhausted"))
        })
        .transpose()
        .map(|revision| revision.unwrap_or(1))
}

fn next_context_component(value: u64) -> Result<u64, Error> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::InvalidRequest("RCS context tuple exhausted"))
}

fn ensure_sqlite_context_tuple(tuple: RcsContextTuple) -> Result<(), Error> {
    [
        tuple.link_generation,
        tuple.session_generation,
        tuple.context_revision,
    ]
    .into_iter()
    .all(|value| value <= i64::MAX as u64)
    .then_some(())
    .ok_or(Error::InvalidRequest("RCS context tuple exhausted"))
}

pub(crate) fn record_link_lifecycle(
    conn: &Connection,
    state: RcsCapabilityState,
    observed_at_ms: i64,
) -> Result<bool, Error> {
    let previous = recorded_link_lifecycle_metadata(conn)?;
    if previous.is_some_and(|previous| previous.state == RcsCapabilityState::Linked)
        || state == RcsCapabilityState::Linked
    {
        record_prior_link(conn)?;
    }
    let changed = previous.is_none_or(|previous| previous.state != state);
    let generation = if changed {
        previous
            .map(|previous| previous.generation)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(Error::InvalidRequest("RCS lifecycle generation exhausted"))?
    } else {
        previous.map(|previous| previous.generation).unwrap_or(0)
    };
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![
            RCS_LINK_LIFECYCLE_KEY,
            serde_json::to_string(&state).map_err(|_| Error::Database)?
        ],
    )?;
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![
            RCS_LINK_LIFECYCLE_OBSERVED_AT_KEY,
            observed_at_ms.to_string()
        ],
    )?;
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![RCS_LINK_LIFECYCLE_GENERATION_KEY, generation.to_string()],
    )?;
    Ok(changed)
}

pub(crate) fn record_prior_link(conn: &Connection) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO NOTHING",
        [RCS_PRIOR_LINK_KEY, "1"],
    )?;
    Ok(())
}

/// Returns whether this database has ever had local linked authority.
/// Legacy databases without the marker derive and persist it from retained mapping history.
pub(crate) fn has_prior_link(conn: &Connection) -> Result<bool, Error> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM metadata WHERE k=?)",
        [RCS_PRIOR_LINK_KEY],
        |row| row.get(0),
    )?;
    if marked {
        return Ok(true);
    }
    let mapped: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_conversation_mappings)",
        [],
        |row| row.get(0),
    )?;
    let linked_context = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| serde_json::from_str::<RcsContext>(&value).map_err(|_| Error::Database))
        .transpose()?
        .is_some_and(|context| {
            context.link_state == RcsLinkState::Linked as u8 && context.has_authentic_go_binding()
        });
    let linked_route = accepted_carrier_route(conn)?.is_some_and(|route| {
        route.context.link_state == RcsLinkState::Linked as u8
            && route.context.has_authentic_go_binding()
    });
    let has_prior_link = mapped || linked_context || linked_route;
    if has_prior_link {
        record_prior_link(conn)?;
    }
    Ok(has_prior_link)
}

pub(crate) fn recorded_link_lifecycle(
    conn: &Connection,
) -> Result<Option<RcsCapabilityState>, Error> {
    conn.query_row(
        "SELECT v FROM metadata WHERE k=?",
        [RCS_LINK_LIFECYCLE_KEY],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|value| serde_json::from_str(&value).map_err(|_| Error::Database))
    .transpose()
}

pub(crate) fn recorded_link_lifecycle_metadata(
    conn: &Connection,
) -> Result<Option<RecordedLinkLifecycle>, Error> {
    let Some(state) = recorded_link_lifecycle(conn)? else {
        return Ok(None);
    };
    let observed_at_ms = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_LINK_LIFECYCLE_OBSERVED_AT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| value.parse().map_err(|_| Error::Database))
        .transpose()?;
    let generation = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_LINK_LIFECYCLE_GENERATION_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| value.parse().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0);
    Ok(Some(RecordedLinkLifecycle {
        state,
        observed_at_ms,
        generation,
    }))
}

pub(crate) fn update_context(
    conn: &Connection,
    observation: &RcsMappingObservation,
) -> Result<ContextUpdate, Error> {
    if observation.context_revision == 0 {
        return Ok(ContextUpdate::Retired);
    }
    let context = context_value(observation);
    let current = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(current) = current {
        let current: RcsContext = match serde_json::from_str(&current) {
            Ok(current) => current,
            Err(_) => {
                let legacy: LegacyRcsContext =
                    serde_json::from_str(&current).map_err(|_| Error::Database)?;
                if (
                    observation.link_generation,
                    observation.session_generation,
                    observation.context_revision,
                ) < (
                    legacy.link_generation,
                    legacy.session_generation,
                    legacy.context_revision,
                ) {
                    return Ok(ContextUpdate::Retired);
                }
                invalidate_all_mappings(conn, "legacy_context")?;
                conn.execute("INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![RCS_CONTEXT_KEY, context])?;
                return Ok(ContextUpdate::Changed);
            }
        };
        if (
            observation.link_generation,
            observation.session_generation,
            observation.context_revision,
        ) < (
            current.link_generation,
            current.session_generation,
            current.context_revision,
        ) {
            return Ok(ContextUpdate::Retired);
        }
        let incoming: RcsContext = serde_json::from_str(&context).map_err(|_| Error::Database)?;
        if (
            observation.link_generation,
            observation.session_generation,
            observation.context_revision,
        ) == (
            current.link_generation,
            current.session_generation,
            current.context_revision,
        ) && incoming != current
        {
            invalidate_all_mappings(conn, "context_contradiction")?;
            conn.execute(
                "DELETE FROM metadata WHERE k=?",
                [RCS_ACCEPTED_CARRIER_ROUTE_KEY],
            )?;
            conn.execute(
                "DELETE FROM metadata WHERE k LIKE 'rcs_carrier_only_proof_v1/%'",
                [],
            )?;
            return Ok(ContextUpdate::Retired);
        }
        if incoming == current {
            return Ok(ContextUpdate::Unchanged);
        }
        if incoming.same_content(&current) {
            conn.execute(
                "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                params![RCS_CONTEXT_KEY, context],
            )?;
            return Ok(ContextUpdate::Advanced);
        }
    }
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![RCS_CONTEXT_KEY, context],
    )?;
    Ok(ContextUpdate::Changed)
}

pub(crate) fn admission_observation_targets_mapping(
    mapping: &RcsMapping,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> bool {
    is_fresh(now_ms, mapping.verified_at_ms)
        && is_fresh(now_ms, observation.observed_at_ms)
        && observation.google_conversation_id == mapping.google_conversation_id
}

pub(crate) fn admission_context_is_v2(conn: &Connection) -> Result<bool, Error> {
    let Some(value) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    if serde_json::from_str::<RcsContext>(&value).is_ok() {
        return Ok(true);
    }
    serde_json::from_str::<LegacyRcsContext>(&value)
        .map(|_| false)
        .map_err(|_| Error::Database)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MappingObservationStatus {
    Exact,
    CurrentWithdrawal,
    Mismatch,
}

pub(crate) fn mapping_observation_status(
    conn: &Connection,
    mapping: &RcsMapping,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<MappingObservationStatus, Error> {
    if !is_fresh(now_ms, mapping.verified_at_ms) {
        return Ok(MappingObservationStatus::Mismatch);
    }
    let Some(context) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(MappingObservationStatus::Mismatch);
    };
    if observation.google_conversation_id != mapping.google_conversation_id
        || context != context_value(observation)
        || observation.link_state != RcsLinkState::Linked
        || mapping.mapping_revision != observation.mapping_revision
        || mapping.verified_at_ms != observation.observed_at_ms
    {
        return Ok(MappingObservationStatus::Mismatch);
    }
    let own_identity = match canonical_e164(&observation.selected_sim_own_identity) {
        Some(identity) if identity == mapping.proof.own_identity => identity,
        _ => return Ok(MappingObservationStatus::Mismatch),
    };
    if !native_attestation_is_current(observation, now_ms, &own_identity) {
        return Ok(MappingObservationStatus::Mismatch);
    }

    let visible = validated_visible_participants(observation).ok();
    let proof_matches = visible.as_ref().is_some_and(|visible| {
        mapping.proof.digest == proof_digest(observation, mapping.class, &own_identity, visible)
    });
    let exact = observation.google_candidate_count == 1
        && observation.conversation_type == RcsConversationType::Rcs
        && observation.status == "eligible"
        && observation.send_mode == RcsSendMode::Automatic
        && !observation.read_only
        && observation.default_outgoing
        && native_observation_is_current(observation, now_ms, &own_identity)
        && proof_matches;
    Ok(if exact {
        MappingObservationStatus::Exact
    } else {
        MappingObservationStatus::CurrentWithdrawal
    })
}

pub(crate) fn context_is_current(
    conn: &Connection,
    link_generation: u64,
    session_generation: u64,
    context_revision: u64,
    require_linked: bool,
) -> Result<bool, Error> {
    let Some(value) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let context: RcsContext = serde_json::from_str(&value).map_err(|_| Error::Database)?;
    Ok((
        context.link_generation,
        context.session_generation,
        context.context_revision,
    ) == (link_generation, session_generation, context_revision)
        && (!require_linked || context.link_state == RcsLinkState::Linked as u8))
}

pub(crate) fn explicit_unlink_context(
    conn: &Connection,
    observed_at_ms: i64,
    now_ms: i64,
) -> Result<(OptionalRcsContextTuple, u64), Error> {
    now_ms
        .checked_sub(observed_at_ms)
        .filter(|age| (0..=RCS_MAPPING_FRESHNESS_MS).contains(age))
        .ok_or(Error::InvalidRequest("unlink context is not current"))?;
    let Some(lifecycle) = recorded_link_lifecycle_metadata(conn)? else {
        return Err(Error::InvalidRequest("explicit unlink context required"));
    };
    if lifecycle.state != RcsCapabilityState::Unlinked
        || lifecycle
            .observed_at_ms
            .is_none_or(|stored| observed_at_ms < stored || !is_fresh(now_ms, stored))
    {
        return Err(Error::InvalidRequest("explicit unlink context required"));
    }
    let Some(value) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok((None, lifecycle.generation));
    };
    let context: RcsContext = serde_json::from_str(&value).map_err(|_| Error::Database)?;
    if !context.has_authentic_go_binding() {
        return Err(Error::InvalidRequest("unlink context is not current"));
    }
    Ok((
        Some((
            context.link_generation,
            context.session_generation,
            context.context_revision,
        )),
        lifecycle.generation,
    ))
}

pub(crate) fn context_matches_carrier_proof(
    conn: &Connection,
    link_generation: u64,
    session_generation: u64,
    context_revision: u64,
    identity_region: &str,
    canonicalizer_revision: u32,
) -> Result<bool, Error> {
    let Some(value) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let context: RcsContext = serde_json::from_str(&value).map_err(|_| Error::Database)?;
    // An empty proof region marks a region-independent (plus-prefixed) canonical recipient.
    Ok(context.link_state == RcsLinkState::Linked as u8
        && context.has_authentic_go_binding()
        && (
            context.link_generation,
            context.session_generation,
            context.context_revision,
        ) == (link_generation, session_generation, context_revision)
        && (identity_region.is_empty()
            || (context.identity_region == identity_region
                && crate::rcs_target::resolved_region(conn)
                    .map_err(|_| Error::Database)?
                    .is_some_and(|region| region == identity_region)))
        && context.canonicalizer_revision == canonicalizer_revision)
}

pub(crate) fn current_link_state(conn: &Connection) -> Result<Option<bool>, Error> {
    if let Some(state) = recorded_link_lifecycle(conn)? {
        return Ok(Some(state == RcsCapabilityState::Linked));
    }
    let value = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    value
        .map(|value| {
            let context: RcsContext = serde_json::from_str(&value).map_err(|_| Error::Database)?;
            Ok(context.link_state == RcsLinkState::Linked as u8)
        })
        .transpose()
}

pub(crate) fn confirmed_own_identity(conn: &Connection) -> Result<Option<String>, Error> {
    let Some(value) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let context: RcsContext = serde_json::from_str(&value).map_err(|_| Error::Database)?;
    Ok((context.link_state == RcsLinkState::Linked as u8)
        .then(|| canonical_e164(&context.own_identity))
        .flatten())
}

pub(crate) fn has_live_mapping(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_conversation_mappings WHERE peppy_conversation_id=? AND invalidated_at_ms IS NULL)",
        [conversation_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

/// Presence of accepted route evidence for the current context; it is not a time fence.
pub(crate) fn carrier_route_context(
    conn: &Connection,
    subscription_id: Option<&str>,
) -> Result<Option<crate::ValidatedCarrierRouteContext>, Error> {
    route_context(conn, subscription_id, None)
}

/// Accepted route evidence that is also current at `now_ms`. Classification uses this form.
pub(crate) fn current_carrier_route_context(
    conn: &Connection,
    now_ms: i64,
) -> Result<Option<crate::ValidatedCarrierRouteContext>, Error> {
    route_context(conn, None, Some(now_ms))
}

pub(crate) fn carrier_route_is_current(
    conn: &Connection,
    subscription_id: &str,
    now_ms: i64,
) -> Result<bool, Error> {
    Ok(route_context(conn, Some(subscription_id), Some(now_ms))?.is_some())
}

fn route_context(
    conn: &Connection,
    subscription_id: Option<&str>,
    now_ms: Option<i64>,
) -> Result<Option<crate::ValidatedCarrierRouteContext>, Error> {
    let Some(value) = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [RCS_CONTEXT_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let context: RcsContext = serde_json::from_str(&value).map_err(|_| Error::Database)?;
    if context.sim_id.is_empty()
        || !context.has_authentic_go_binding()
        || context.link_state != RcsLinkState::Linked as u8
        || subscription_id.is_some_and(|subscription_id| subscription_id != context.sim_id)
    {
        return Ok(None);
    }
    let Some(route) = accepted_carrier_route(conn)? else {
        return Ok(None);
    };
    if route.context != context
        || now_ms.is_some_and(|now_ms| !is_fresh(now_ms, route.accepted_at_ms))
    {
        return Ok(None);
    }
    Ok(Some(crate::ValidatedCarrierRouteContext {
        subscription_id: context.sim_id.clone(),
        link_generation: context.link_generation,
        session_generation: context.session_generation,
        context_revision: context.context_revision,
        go_runtime_id: context.go_runtime_id,
        go_run_generation: context.go_run_generation,
        go_stream_epoch: context.go_stream_epoch,
        identity_region: context.identity_region,
        canonicalizer_revision: context.canonicalizer_revision,
        confirmed_own_identity: Some(route.own_identity),
    }))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct AcceptedCarrierRoute {
    context: RcsContext,
    own_identity: String,
    /// Records written before acceptance times existed read as stale (zero) and must be re-observed.
    #[serde(default)]
    accepted_at_ms: i64,
}

fn accepted_carrier_route(conn: &Connection) -> Result<Option<AcceptedCarrierRoute>, Error> {
    conn.query_row(
        "SELECT v FROM metadata WHERE k=?",
        [RCS_ACCEPTED_CARRIER_ROUTE_KEY],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|value| serde_json::from_str(&value).map_err(|_| Error::Database))
    .transpose()
}

fn record_accepted_carrier_route(
    conn: &Connection,
    observation: &RcsMappingObservation,
    now_ms: i64,
) -> Result<(), Error> {
    let Some(own_identity) = canonical_e164(&observation.selected_sim_own_identity) else {
        return Ok(());
    };
    if !native_settings_are_current(observation, now_ms, &own_identity) {
        return Ok(());
    }
    let context: RcsContext =
        serde_json::from_str(&context_value(observation)).map_err(|_| Error::Database)?;
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![
            RCS_ACCEPTED_CARRIER_ROUTE_KEY,
            serde_json::to_string(&AcceptedCarrierRoute {
                context,
                own_identity,
                accepted_at_ms: [
                    observation.observed_at_ms,
                    observation.carrier_binding.route_observed_at_ms,
                    observation.native_evidence.settings_validated_at_ms,
                    observation.native_evidence.conversation_observed_at_ms,
                ]
                .into_iter()
                .min()
                .unwrap_or(now_ms),
            })
            .map_err(|_| Error::Database)?
        ],
    )?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct RcsContext {
    link_generation: u64,
    session_generation: u64,
    context_revision: u64,
    identity_region: String,
    own_identity: String,
    sim_id: String,
    outgoing_id: String,
    sim_participant_id: String,
    own_number: String,
    sim_payload_two: i32,
    sim_payload_sim_number: i32,
    canonicalizer_revision: u32,
    link_state: u8,
    #[serde(default)]
    go_runtime_id: String,
    #[serde(default)]
    go_run_generation: u64,
    #[serde(default)]
    go_stream_epoch: u64,
    #[serde(default)]
    go_pairing_evidence_id: String,
}

impl RcsContext {
    fn has_authentic_go_binding(&self) -> bool {
        !self.go_runtime_id.is_empty() && !self.go_pairing_evidence_id.is_empty()
    }

    fn same_content(&self, other: &Self) -> bool {
        self.identity_region == other.identity_region
            && self.own_identity == other.own_identity
            && self.sim_id == other.sim_id
            && self.outgoing_id == other.outgoing_id
            && self.sim_participant_id == other.sim_participant_id
            && self.own_number == other.own_number
            && self.sim_payload_two == other.sim_payload_two
            && self.sim_payload_sim_number == other.sim_payload_sim_number
            && self.canonicalizer_revision == other.canonicalizer_revision
            && self.link_state == other.link_state
            && self.go_pairing_evidence_id == other.go_pairing_evidence_id
    }
}

fn context_value(observation: &RcsMappingObservation) -> String {
    serde_json::to_string(&RcsContext {
        link_generation: observation.link_generation,
        session_generation: observation.session_generation,
        context_revision: observation.context_revision,
        identity_region: observation.identity_region.clone(),
        own_identity: canonical_e164(&observation.selected_sim_own_identity).unwrap_or_default(),
        sim_id: observation.selected_sim_id.clone(),
        outgoing_id: observation.outgoing.outgoing_id.clone(),
        sim_participant_id: observation.outgoing.sim_participant_id.clone(),
        own_number: observation.carrier_binding.own_number_raw.clone(),
        sim_payload_two: observation.outgoing.sim_payload.two,
        sim_payload_sim_number: observation.outgoing.sim_payload.sim_number,
        canonicalizer_revision: observation.canonicalizer_revision,
        link_state: observation.link_state as u8,
        go_runtime_id: observation.native_evidence.lifetime.runtime_id.clone(),
        go_run_generation: observation.native_evidence.lifetime.run_generation,
        go_stream_epoch: observation.native_evidence.settings_stream_epoch,
        go_pairing_evidence_id: observation.carrier_binding.same_handset_evidence_id.clone(),
    })
    .expect("RCS context is serializable")
}

#[derive(Deserialize)]
struct LegacyRcsContext {
    link_generation: u64,
    session_generation: u64,
    context_revision: u64,
}

fn invalidate_for_refusal(
    conn: &Connection,
    observation: &RcsMappingObservation,
    code: &str,
) -> Result<(), Error> {
    if code == RcsMappingRefusal::MappingConflict.code() {
        let own_identity = canonical_identity(&observation.selected_sim_own_identity);
        let participant = observation
            .participants
            .iter()
            .filter(|participant| participant.is_visible && !participant.is_me)
            .filter_map(|participant| canonical_identity(&participant.identity))
            .find(|identity| own_identity.as_deref() != Some(identity.as_str()))
            .or(own_identity);
        if let Some(participant) = participant {
            let indexed = indexed_conversation(conn, &participant)?.map(|id| id.to_string());
            conn.execute(
                "UPDATE rcs_conversation_mappings SET invalidated_at_ms=verified_at_ms, invalidation_code=? WHERE invalidated_at_ms IS NULL AND (peppy_conversation_id=? OR EXISTS(SELECT 1 FROM rcs_mapping_proofs p WHERE p.peppy_conversation_id=rcs_conversation_mappings.peppy_conversation_id AND p.mapping_revision=rcs_conversation_mappings.mapping_revision AND p.canonical_participant=?))",
                params![code, indexed, participant],
            )?;
        }
    }
    conn.execute(
        "UPDATE rcs_conversation_mappings SET invalidated_at_ms=verified_at_ms, invalidation_code=? WHERE google_conversation_id=? AND invalidated_at_ms IS NULL",
        params![code, observation.google_conversation_id],
    )?;
    Ok(())
}

pub(crate) fn invalidate_mapping(
    conn: &Connection,
    conversation_id: ConversationId,
    code: &str,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE rcs_conversation_mappings SET invalidated_at_ms=verified_at_ms, invalidation_code=? WHERE peppy_conversation_id=? AND invalidated_at_ms IS NULL",
        params![code, conversation_id.to_string()],
    )?;
    Ok(())
}

pub(crate) fn invalidate_all_mappings(conn: &Connection, code: &str) -> Result<(), Error> {
    conn.execute(
        "UPDATE rcs_conversation_mappings SET invalidated_at_ms=verified_at_ms, invalidation_code=? WHERE invalidated_at_ms IS NULL",
        [code],
    )?;
    Ok(())
}

pub(crate) fn clear_accepted_carrier_route(conn: &Connection) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM metadata WHERE k=?",
        [RCS_ACCEPTED_CARRIER_ROUTE_KEY],
    )?;
    Ok(())
}

fn put(conn: &Connection, mapping: &RcsMapping) -> Result<(), Error> {
    let class = match mapping.class {
        RcsMappingClass::OneToOne => "one_to_one",
        RcsMappingClass::SelfChat => "self_chat",
    };
    conn.execute("INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code) VALUES(?,?,?,?,?,?,?,NULL,NULL) ON CONFLICT(peppy_conversation_id) DO UPDATE SET google_conversation_id=excluded.google_conversation_id,class=excluded.class,proof_version=excluded.proof_version,proof_hash=excluded.proof_hash,mapping_revision=excluded.mapping_revision,verified_at_ms=excluded.verified_at_ms,invalidated_at_ms=NULL,invalidation_code=NULL", params![mapping.conversation_id.to_string(), mapping.google_conversation_id, class, mapping.proof_version, mapping.proof.digest.to_vec(), mapping.mapping_revision, mapping.verified_at_ms])?;
    conn.execute("INSERT INTO rcs_mapping_proofs(peppy_conversation_id,mapping_revision,canonical_participant,identity_region,own_identity) VALUES(?,?,?,?,?)", params![mapping.conversation_id.to_string(), mapping.mapping_revision, mapping.proof.canonical_participant, mapping.proof.identity_region, mapping.proof.own_identity])?;
    Ok(())
}

pub(crate) fn get(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<RcsMapping>, Error> {
    conn.query_row("SELECT m.google_conversation_id,m.class,m.proof_version,m.proof_hash,m.mapping_revision,m.verified_at_ms,p.canonical_participant,p.identity_region,p.own_identity FROM rcs_conversation_mappings m JOIN rcs_mapping_proofs p ON p.peppy_conversation_id=m.peppy_conversation_id AND p.mapping_revision=m.mapping_revision WHERE m.peppy_conversation_id=? AND m.invalidated_at_ms IS NULL", [conversation_id.to_string()], |r| {
        let digest: Vec<u8> = r.get(3)?;
        let digest: [u8; 32] = digest.try_into().map_err(|_| rusqlite::Error::InvalidColumnType(3, "proof_hash".into(), rusqlite::types::Type::Blob))?;
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?, digest, r.get::<_, u64>(4)?, r.get::<_, i64>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, String>(8)?))
    }).optional()?.map(|(google, class, version, digest, revision, verified, participant, region, own)| Ok(RcsMapping { conversation_id, google_conversation_id: google, class: match class.as_str() { "one_to_one" => RcsMappingClass::OneToOne, "self_chat" => RcsMappingClass::SelfChat, _ => return Err(Error::Database) }, proof_version: version, proof: RcsMappingProof { canonical_participant: participant, identity_region: region, own_identity: own, digest }, mapping_revision: revision, verified_at_ms: verified })).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DeviceId, Direction, MessageId, MessagePayload, MessageRecord, SourceSequence, Transport,
    };

    fn metadata_connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE rcs_conversation_mappings(id INTEGER PRIMARY KEY)",
            [],
        )
        .unwrap();
        conn
    }

    #[test]
    fn legacy_previous_linked_lifecycle_marks_prior_link_before_unlinked_overwrite() {
        let conn = metadata_connection();
        conn.execute(
            "INSERT INTO metadata(k,v) VALUES(?,?)",
            params![
                RCS_LINK_LIFECYCLE_KEY,
                serde_json::to_string(&RcsCapabilityState::Linked).unwrap()
            ],
        )
        .unwrap();
        record_link_lifecycle(&conn, RcsCapabilityState::Unlinked, 1_001).unwrap();
        assert!(has_prior_link(&conn).unwrap());
    }

    #[test]
    fn marker_absent_authentic_linked_context_derives_prior_link() {
        let conn = metadata_connection();
        let context = RcsContext {
            link_generation: 1,
            session_generation: 1,
            context_revision: 1,
            identity_region: "US".into(),
            own_identity: "+12025550100".into(),
            sim_id: "sim".into(),
            outgoing_id: "outgoing".into(),
            sim_participant_id: "participant".into(),
            own_number: "+12025550100".into(),
            sim_payload_two: 2,
            sim_payload_sim_number: 1,
            canonicalizer_revision: RCS_CANONICALIZER_REVISION,
            link_state: RcsLinkState::Linked as u8,
            go_runtime_id: "runtime".into(),
            go_run_generation: 1,
            go_stream_epoch: 1,
            go_pairing_evidence_id: "pairing".into(),
        };
        conn.execute(
            "INSERT INTO metadata(k,v) VALUES(?,?)",
            params![RCS_CONTEXT_KEY, serde_json::to_string(&context).unwrap()],
        )
        .unwrap();
        record_link_lifecycle(&conn, RcsCapabilityState::Unlinked, 1_001).unwrap();
        assert!(has_prior_link(&conn).unwrap());
    }

    fn observation() -> RcsMappingObservation {
        RcsMappingObservation {
            google_conversation_id: "google".into(),
            google_candidate_count: 1,
            participants: vec![RcsParticipantObservation {
                identity: "raw-peer".into(),
                google_participant_id: "google-peer".into(),
                identifier_type: 1,
                is_visible: true,
                is_me: false,
            }],
            conversation_type: RcsConversationType::Rcs,
            status: "eligible".into(),
            send_mode: RcsSendMode::Automatic,
            read_only: false,
            default_outgoing: true,
            selected_sim_id: "android-subscription-7".into(),
            selected_sim_own_identity: "+12025550100".into(),
            carrier_binding: NativeCarrierRouteBinding {
                carrier_route_id: "android-subscription-7".into(),
                android_subscription_id: 7,
                is_current_default_sms: true,
                own_number_raw: "+12025550100".into(),
                own_number_source: crate::NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
                route_observed_at_ms: 1_000,
                route_context_revision: 1,
                same_handset_evidence_id: "verified-handset".into(),
            },
            outgoing: NativeRcsOutgoing {
                outgoing_id: "google-outgoing".into(),
                sim_participant_id: "google-outgoing".into(),
                own_identity_raw: "+12025550100".into(),
                sim_payload: crate::NativeRcsSimPayload {
                    two: 2,
                    sim_number: 7,
                },
                rcs_chats_enabled: true,
            },
            native_evidence: NativeRcsEvidence {
                lifetime: crate::NativeRcsLifetime {
                    runtime_id: "runtime".into(),
                    run_generation: 1,
                    link_generation: 1,
                    session_generation: 1,
                    context_revision: 1,
                },
                lookup_id: "lookup".into(),
                lookup_complete: true,
                google_candidate_count: 1,
                settings_revision: 1,
                settings_provenance: NativeSettingsProvenance::CurrentEvent,
                settings_observed_at_ms: 1_000,
                settings_stream_epoch: 1,
                settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
                current_settings_sims: vec![NativeRcsOutgoing {
                    outgoing_id: "google-outgoing".into(),
                    sim_participant_id: "google-outgoing".into(),
                    own_identity_raw: "+12025550100".into(),
                    sim_payload: crate::NativeRcsSimPayload {
                        two: 2,
                        sim_number: 7,
                    },
                    rcs_chats_enabled: true,
                }],
                settings_validated_at_ms: 1_000,
                conversation_observed_at_ms: 1_000,
            },
            identity_region: "ZZ".into(),
            observed_at_ms: 1_000,
            link_generation: 1,
            session_generation: 1,
            context_revision: 1,
            canonicalizer_revision: 1,
            mapping_revision: 1,
            link_state: RcsLinkState::Linked,
        }
    }

    #[test]
    fn indexed_thread_anchors_on_merged_child_message() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages(conversation_id TEXT NOT NULL,effective_conversation_id TEXT NOT NULL,payload TEXT NOT NULL);
             CREATE TABLE conversation_group_members(conversation_id TEXT NOT NULL,canonical_address TEXT NOT NULL);",
        ).unwrap();
        let survivor = ConversationId::new();
        let child = ConversationId::new();
        let payload = MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: child,
                source_sequence: SourceSequence(1),
                attachments: Vec::new(),
            },
            source_device_id: DeviceId::new(),
            provider_message_id: None,
            sender_address: Some("+12025550123".into()),
            recipients: Vec::new(),
            subject: None,
            body: String::new(),
            transport: Transport::Sms,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: true,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        };
        conn.execute(
            "INSERT INTO messages VALUES(?,?,?)",
            params![
                child.to_string(),
                survivor.to_string(),
                serde_json::to_string(&payload).unwrap()
            ],
        )
        .unwrap();
        assert!(matches!(
            indexed_thread(&conn, survivor, "+12025550123").unwrap(),
            IndexedThread::OneToOne
        ));
    }

    #[test]
    fn revalidation_rejects_a_visible_malformed_participant_without_mutating_storage() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY,v TEXT NOT NULL); CREATE TABLE messages(conversation_id TEXT NOT NULL,payload TEXT NOT NULL); CREATE TABLE rcs_conversation_mappings(peppy_conversation_id TEXT PRIMARY KEY,google_conversation_id TEXT NOT NULL,class TEXT NOT NULL,proof_version INTEGER NOT NULL,proof_hash BLOB NOT NULL,mapping_revision INTEGER NOT NULL,verified_at_ms INTEGER NOT NULL,invalidated_at_ms INTEGER,invalidation_code TEXT); CREATE TABLE rcs_mapping_proofs(peppy_conversation_id TEXT NOT NULL,mapping_revision INTEGER NOT NULL,canonical_participant TEXT NOT NULL,identity_region TEXT NOT NULL,own_identity TEXT NOT NULL,PRIMARY KEY(peppy_conversation_id,mapping_revision));").unwrap();
        let observation = observation();
        let conversation_id = ConversationId::new();
        let payload = MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id,
                source_sequence: SourceSequence(1),
                attachments: Vec::new(),
            },
            source_device_id: DeviceId::new(),
            provider_message_id: None,
            sender_address: Some("raw-peer".into()),
            recipients: Vec::new(),
            subject: None,
            body: String::new(),
            transport: Transport::Sms,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: true,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        };
        conn.execute(
            "INSERT INTO messages(conversation_id,payload) VALUES(?,?)",
            params![
                conversation_id.to_string(),
                serde_json::to_string(&payload).unwrap()
            ],
        )
        .unwrap();
        let visible = validated_visible_participants(&observation).unwrap();
        let mapping = RcsMapping {
            conversation_id,
            google_conversation_id: observation.google_conversation_id.clone(),
            class: RcsMappingClass::OneToOne,
            proof_version: RCS_MAPPING_PROOF_VERSION,
            proof: RcsMappingProof {
                canonical_participant: "raw:raw-peer".into(),
                identity_region: observation.identity_region.clone(),
                own_identity: "+12025550100".into(),
                digest: proof_digest(
                    &observation,
                    RcsMappingClass::OneToOne,
                    "+12025550100",
                    &visible,
                ),
            },
            mapping_revision: 1,
            verified_at_ms: 1_000,
        };
        put(&conn, &mapping).unwrap();
        assert!(matches!(
            update_context(&conn, &observation).unwrap(),
            ContextUpdate::Changed
        ));
        assert_eq!(
            mapping_observation_status(&conn, &mapping, &observation, 1_000).unwrap(),
            MappingObservationStatus::Exact
        );
        let mut malformed = observation;
        malformed.participants.push(RcsParticipantObservation {
            identity: "+not-an-identity".into(),
            google_participant_id: "malformed-google-peer".into(),
            identifier_type: 1,
            is_visible: true,
            is_me: false,
        });
        assert_ne!(
            mapping_observation_status(&conn, &mapping, &malformed, 1_000).unwrap(),
            MappingObservationStatus::Exact
        );
        assert_eq!(get(&conn, conversation_id).unwrap(), Some(mapping));
    }
    fn indexed(client: &crate::Client, address: &str) -> Option<String> {
        client
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [address],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn capture(client: &crate::Client, conversation: ConversationId, sender: &str, row: &str) {
        client
            .capture_incoming(crate::IncomingSms {
                conversation_id: Some(conversation),
                sender_address: sender.into(),
                body: String::new(),
                provider_message_id: Some(row.into()),
                imported: true,
            })
            .unwrap();
    }

    #[test]
    fn a_group_thread_never_holds_a_numbers_index_entry() {
        let directory = tempfile::tempdir().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("index.db"),
                vault_id: crate::VaultId::new(),
                device_id: DeviceId::new(),
            },
            crate::DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        let (group, direct) = (ConversationId::new(), ConversationId::new());
        // An entry written before the thread was known to be a group.
        capture(&client, group, "+12025550123", "row-1");
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?1,'+12025550123'),(?1,'+12025550177')",
                [group.to_string()],
            )
            .unwrap();

        capture(&client, group, "+12025550177", "row-2");
        capture(&client, direct, "+12025550123", "row-3");

        assert_eq!(indexed(&client, "+12025550177"), None);
        assert_eq!(indexed(&client, "+12025550123"), Some(direct.to_string()));
    }

    #[test]
    fn bootstrap_resolution_of_unknown_numbers_reads_only_the_number_index() {
        // No `messages` table exists, so any read of message history would fail.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE addresses(address TEXT PRIMARY KEY, conversation_id TEXT NOT NULL);",
        )
        .unwrap();
        let owned = (0..MAX_RCS_BOOTSTRAP_CANDIDATES)
            .map(|index| format!("participant-{index}"))
            .collect::<Vec<_>>();
        let candidates = owned
            .iter()
            .map(|identity| (identity.as_str(), "google-conversation"))
            .collect::<Vec<_>>();

        let resolutions = resolve_rcs_bootstrap_conversations(&conn, &candidates).unwrap();

        assert_eq!(
            resolutions,
            vec![RcsBootstrapResolution::Missing; MAX_RCS_BOOTSTRAP_CANDIDATES]
        );
    }

    #[test]
    fn verify_and_store_for_send_keeps_indexed_thread_unanchored_semantics_without_command_message()
    {
        let open_with_national_sms = |device_id: DeviceId| {
            let directory = tempfile::tempdir().unwrap();
            let client = crate::Client::open(
                crate::ClientConfig {
                    database_path: directory.path().join("send-unanchored.db"),
                    vault_id: crate::VaultId::new(),
                    device_id,
                },
                crate::DatabaseKey::new(&[7; 32]).unwrap(),
            )
            .unwrap();
            {
                let guard = client.lock().unwrap();
                guard
                    .conn
                    .execute(
                        "INSERT INTO contact_books(id,owner_device_id,generation,state,body,forgotten) VALUES('book-us',?,1,'active','{\"region\":\"US\"}',0)",
                        [device_id.to_string()],
                    )
                    .unwrap();
            }
            (directory, client)
        };

        let send_obs = || {
            let mut obs = observation();
            obs.identity_region = "US".into();
            obs.participants[0].identity = "+12025550123".into();
            obs
        };
        let send_command = |device_id: DeviceId, conversation_id: ConversationId| MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id,
                source_sequence: SourceSequence(2),
                attachments: Vec::new(),
            },
            source_device_id: device_id,
            provider_message_id: None,
            sender_address: None,
            recipients: vec!["+12025550123".into()],
            subject: None,
            body: "hello".into(),
            transport: Transport::Sms,
            direction: Direction::Outgoing,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: Some(1_000),
            mms_context: None,
        };

        // Case 1: addresses["+12025550123"] points to nat_conv; without the outgoing command in
        // `messages`, send maps (line 232 keeps OneToOne-only check) without setting receive guard.
        {
            let device_id = DeviceId::new();
            let (_directory, client) = open_with_national_sms(device_id);
            let nat_conv = ConversationId::new();
            capture(&client, nat_conv, "2025550123", "row-national");

            let guard = client.lock().unwrap();
            assert!(matches!(
                indexed_thread(&guard.conn, nat_conv, "+12025550123").unwrap(),
                IndexedThread::Unanchored { national_sms: true }
            ));
            let (outcome, retirable) = verify_and_store_for_send(
                &guard.conn,
                &send_obs(),
                &send_command(device_id, nat_conv),
                1_000,
            )
            .unwrap();
            assert!(!retirable);
            assert!(
                matches!(outcome, RcsMappingOutcome::Mapped(ref mapping) if mapping.conversation_id == nat_conv),
                "{outcome:?}"
            );
            let guarded: Option<String> = guard
                .conn
                .query_row(
                    "SELECT v FROM metadata WHERE k=?",
                    [format!("{RECEIVE_GUARD_KEY_PREFIX}{nat_conv}")],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
            assert_eq!(guarded, None);
        }

        // Case 2: addresses["+12025550123"] points to another conversation; a national-only
        // sibling without the command in `messages` refuses with PeppyConversationAmbiguous (line 689).
        {
            let device_id = DeviceId::new();
            let (_directory, client) = open_with_national_sms(device_id);
            let other_conv = ConversationId::new();
            let sibling_nat = ConversationId::new();
            capture(&client, other_conv, "+12025550123", "row-other");
            capture(&client, sibling_nat, "2025550123", "row-national");

            let guard = client.lock().unwrap();
            assert!(matches!(
                indexed_thread(&guard.conn, sibling_nat, "+12025550123").unwrap(),
                IndexedThread::Unanchored { national_sms: true }
            ));
            let (outcome, retirable) = verify_and_store_for_send(
                &guard.conn,
                &send_obs(),
                &send_command(device_id, sibling_nat),
                1_000,
            )
            .unwrap();
            assert!(!retirable);
            assert_eq!(
                outcome,
                RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous)
            );
        }
    }
}
