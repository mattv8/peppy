//! Gateway-local RCS media send ledger, Google media references, tmp-ID dedup, and the sanitized
//! projections synced between devices. Google media IDs, keys, and references stay in this
//! SQLCipher database; payloads carry only Peppy descriptors and per-attachment states.
//!
//! Every mutator takes a `Transaction` so a multi-row transition commits or rolls back as one.
//! The ledger entry points are consumed by CORE-A2 admission and bindings, so they are unused in
//! this lane's build until that lane lands.
#![allow(dead_code)]
use super::*;
use crate::media::{MAX_ATTACHMENT_CIPHERTEXT_BYTES, MAX_ATTACHMENT_PLAINTEXT_BYTES};
use crate::rcs_native::NativeRcsMedia;
use crate::rcs_receive::RcsIncomingAttachment;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rusqlite::Transaction;
use serde::Deserialize;
use serde::Serialize;

/// Attachments per RCS command: one ledger row each. Shares the MMS ceiling.
pub(crate) const MAX_RCS_MEDIA_ATTACHMENTS: usize = MAX_MMS_ATTACHMENTS;
/// Text rides in its own split caption send and keeps the existing text-send bound.
const MAX_RCS_TEXT_BYTES: usize = 4096;
pub const RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES: u64 = 128 * 1024 * 1024;

/// Strictly local SQLCipher table tracking the split outgoing caption for RCS media commands.
/// Initialized idempotently on open without bumping the shared schema version.
pub(crate) fn initialize_caption_ledger(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS rcs_media_caption_ledger(
            command_id TEXT PRIMARY KEY,
            state TEXT NOT NULL CHECK(state IN ('pending','permit_issued','committed','accepted','outcome_unknown','refused')),
            permit_at_ms INTEGER,
            tmp_id TEXT NOT NULL UNIQUE,
            google_conversation_id TEXT
        );",
    )?;
    Ok(())
}

/// Replicated, renderer-safe identity for one incoming RCS media slot. Google references remain
/// in `rcs_media_receive_local` and are intentionally not represented here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RcsMediaSlotMetadata {
    pub media_type: String,
    pub display_name: String,
    pub plaintext_bytes: u64,
}

impl RcsMediaSlotMetadata {
    fn is_valid(&self) -> bool {
        !self.media_type.is_empty()
            && self.media_type.len() <= 255
            && !self.display_name.is_empty()
            && self.display_name.len() <= 1024
            && self.plaintext_bytes <= i64::MAX as u64
    }
}
/// Bounds one opaque Google reference stored in SQLCipher.
const MAX_MEDIA_REF_BYTES: usize = 16 * 1024;
/// Google gives no reference TTL, so older references are uploaded again before permit issuance.
const REFERENCE_MAX_AGE_MS: i64 = 60 * 60 * 1000;
/// Failed pre-permit upload attempts per attachment before the attachment is refused as `failed`.
pub(crate) const MAX_PRE_PERMIT_UPLOAD_FAILURES: i64 = 3;
const TERMINAL_SQL: &str = "'accepted','outcome_unknown','refused'";
const ROW_COLUMNS: &str = "attachment_index,attachment_id,state,uploaded_at_ms,permit_at_ms,tmp_id";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LedgerState {
    Pending,
    Uploading,
    ReferenceReady,
    PermitIssued,
    Committed,
    Accepted,
    OutcomeUnknown,
    Refused,
}

impl LedgerState {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Uploading => "uploading",
            Self::ReferenceReady => "reference_ready",
            Self::PermitIssued => "permit_issued",
            Self::Committed => "committed",
            Self::Accepted => "accepted",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Refused => "refused",
        }
    }

    fn from_code(value: &str) -> Result<Self, Error> {
        Ok(match value {
            "pending" => Self::Pending,
            "uploading" => Self::Uploading,
            "reference_ready" => Self::ReferenceReady,
            "permit_issued" => Self::PermitIssued,
            "committed" => Self::Committed,
            "accepted" => Self::Accepted,
            "outcome_unknown" => Self::OutcomeUnknown,
            "refused" => Self::Refused,
            _ => return Err(Error::Database),
        })
    }

    const fn is_terminal(self) -> bool {
        matches!(self, Self::Accepted | Self::OutcomeUnknown | Self::Refused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptionState {
    Pending,
    PermitIssued,
    Committed,
    Accepted,
    OutcomeUnknown,
    Refused,
}

impl CaptionState {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::PermitIssued => "permit_issued",
            Self::Committed => "committed",
            Self::Accepted => "accepted",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Refused => "refused",
        }
    }

    fn from_code(value: &str) -> Result<Self, Error> {
        Ok(match value {
            "pending" => Self::Pending,
            "permit_issued" => Self::PermitIssued,
            "committed" => Self::Committed,
            "accepted" => Self::Accepted,
            "outcome_unknown" => Self::OutcomeUnknown,
            "refused" => Self::Refused,
            _ => return Err(Error::Database),
        })
    }

    pub(crate) const fn is_terminal(self) -> bool {
        matches!(self, Self::Accepted | Self::OutcomeUnknown | Self::Refused)
    }
}

/// One materialized gateway-local caption ledger row for a media+caption RCS command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CaptionRow {
    pub(crate) command_id: CommandId,
    pub(crate) state: CaptionState,
    pub(crate) permit_at_ms: Option<i64>,
    pub(crate) tmp_id: String,
    pub(crate) google_conversation_id: Option<String>,
}

/// Side effects the client wrapper applies after `record_caption_outcome`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CaptionOutcomeReport {
    pub(crate) set_confirmation_at_ms: Option<i64>,
    pub(crate) clear_confirmation: bool,
    pub(crate) emit_message_failed: bool,
}

/// One materialized `(command_id, attachment_index)` ledger row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LedgerRow {
    pub(crate) attachment_index: u32,
    pub(crate) attachment_id: AttachmentId,
    pub(crate) state: LedgerState,
    pub(crate) uploaded_at_ms: Option<i64>,
    pub(crate) permit_at_ms: Option<i64>,
    pub(crate) tmp_id: Option<String>,
}

/// One attachment of a command before its ledger rows exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlannedAttachment {
    pub(crate) attachment_index: u32,
    pub(crate) attachment_id: AttachmentId,
    pub(crate) tmp_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermitDecision {
    Issued,
    /// The reference was missing, unreadable, or at least an hour old. The row is pending again.
    ReuploadRequired,
}

/// What a recorded outcome means for the attachment and its command. Refused remaining indexes
/// all share the `members_changed` reason, because that is the only code that refuses them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutcomeReport {
    pub(crate) sync: RcsMediaSyncState,
    pub(crate) reason: Option<RcsMediaNotSentReason>,
    pub(crate) refused_indexes: Vec<u32>,
    pub(crate) publish_current: bool,
    pub(crate) caption_refused_with_accepted_attachment: bool,
}

/// Plans one ledger row per attachment in index order.
pub(crate) fn plan_expansion(
    text: &str,
    attachments: &[AttachmentId],
) -> Result<Vec<PlannedAttachment>, Error> {
    if attachments.is_empty() || attachments.len() > MAX_RCS_MEDIA_ATTACHMENTS {
        return Err(Error::InvalidRequest("RCS media attachment count"));
    }
    if text.len() > MAX_RCS_TEXT_BYTES {
        return Err(Error::InvalidRequest("RCS text"));
    }
    let mut plan = Vec::with_capacity(attachments.len());
    for (position, attachment_id) in attachments.iter().enumerate() {
        plan.push(PlannedAttachment {
            attachment_index: u32::try_from(position).map_err(|_| Error::Database)?,
            attachment_id: *attachment_id,
            tmp_id: uuid::Uuid::new_v4().to_string(),
        });
    }
    Ok(plan)
}

/// Inserts the command's pending ledger rows and their tmp-ID dedup rows. Returns `Ok(false)`
/// when the same plan already exists, so a replayed admission is a no-op. A different attachment
/// list for an existing command is refused.
pub(crate) fn materialize(
    tx: &Transaction<'_>,
    command_id: CommandId,
    plan: &[PlannedAttachment],
) -> Result<bool, Error> {
    materialize_with_caption(tx, command_id, plan, false)
}

/// Inserts the command's pending attachment ledger rows and, when `has_caption` is true, atomically
/// inserts its split `rcs_media_caption_ledger` row with a distinct `tmp_id`.
pub(crate) fn materialize_with_caption(
    tx: &Transaction<'_>,
    command_id: CommandId,
    plan: &[PlannedAttachment],
    has_caption: bool,
) -> Result<bool, Error> {
    let existing = ledger_rows(tx, command_id)?;
    if !existing.is_empty() {
        let same = existing.len() == plan.len()
            && existing.iter().zip(plan).all(|(row, planned)| {
                row.attachment_index == planned.attachment_index
                    && row.attachment_id == planned.attachment_id
            });
        return if same {
            Ok(false)
        } else {
            Err(Error::InvalidRequest("RCS media plan changed"))
        };
    }
    for planned in plan {
        tx.execute(
            "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?,?,?,'pending',?)",
            params![
                command_id.to_string(),
                i64::from(planned.attachment_index),
                planned.attachment_id.to_string(),
                planned.tmp_id
            ],
        )?;
        tx.execute(
            "INSERT INTO rcs_media_tmp_dedup(google_tmp_id,command_id,attachment_index) VALUES(?,?,?)",
            params![
                planned.tmp_id,
                command_id.to_string(),
                i64::from(planned.attachment_index)
            ],
        )?;
    }
    if has_caption {
        let caption_tmp_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO rcs_media_caption_ledger(command_id,state,tmp_id) VALUES(?,'pending',?)",
            params![command_id.to_string(), caption_tmp_id],
        )?;
    }
    Ok(true)
}

/// Maps a Google tmp ID back to its command and attachment index, for echo and recovery dedup.
pub(crate) fn attachment_for_tmp_id(
    conn: &Connection,
    tmp_id: &str,
) -> Result<Option<(CommandId, u32)>, Error> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT command_id,attachment_index FROM rcs_media_tmp_dedup WHERE google_tmp_id=?",
            params![tmp_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(command, index)| -> Result<(CommandId, u32), Error> {
        Ok((
            parse(&command)?,
            u32::try_from(index).map_err(|_| Error::Database)?,
        ))
    })
    .transpose()
}

pub(crate) fn bind_echo_target(
    conn: &Connection,
    command: CommandId,
    index: u32,
    google_conversation: &str,
) -> Result<(), Error> {
    let key = format!("rcs-media-target:{command}:{index}");
    if get_meta(conn, &key)?.is_some_and(|stored| stored != google_conversation) {
        return Err(Error::Conflict);
    }
    set_meta(conn, &key, google_conversation)
}

pub(crate) fn echo_slot(
    conn: &Connection,
    device: DeviceId,
    conversation: ConversationId,
    google_conversation: &str,
    tmp_id: &str,
) -> Result<Option<(CommandId, u32, MessageId)>, Error> {
    let Some((command, index)) = attachment_for_tmp_id(conn, tmp_id)? else {
        return Ok(None);
    };
    if !ledger_rows(conn, command)?.iter().any(|row| {
        row.attachment_index == index
            && row.tmp_id.as_deref() == Some(tmp_id)
            && matches!(
                row.state,
                LedgerState::Committed | LedgerState::Accepted | LedgerState::OutcomeUnknown
            )
    }) {
        return Ok(None);
    }
    if get_meta(conn, &format!("rcs-media-target:{command}:{index}"))?.as_deref()
        != Some(google_conversation)
    {
        return Ok(None);
    }
    let id: Option<String> = conn
        .query_row(
            "SELECT message_id FROM commands WHERE command_id=? AND gateway_device_id=?",
            params![command.to_string(), device.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(None);
    };
    let id = parse(&id)?;
    let Some(message) = load_message(conn, id)? else {
        return Ok(None);
    };
    Ok(
        (message.direction == Direction::Outgoing
            && message.record.conversation_id == conversation)
            .then_some((command, index, id)),
    )
}

/// Maps a Google tmp ID back to the command that owns the split caption send.
pub(crate) fn caption_for_tmp_id(
    conn: &Connection,
    tmp_id: &str,
) -> Result<Option<CommandId>, Error> {
    let row: Option<String> = conn
        .query_row(
            "SELECT command_id FROM rcs_media_caption_ledger WHERE tmp_id=?",
            params![tmp_id],
            |row| row.get(0),
        )
        .optional()?;
    row.map(|command| parse(&command)).transpose()
}

pub(crate) fn echo_caption(
    conn: &Connection,
    device: DeviceId,
    conversation: ConversationId,
    google_conversation: &str,
    tmp_id: &str,
) -> Result<Option<(CommandId, MessageId)>, Error> {
    let Some(command) = caption_for_tmp_id(conn, tmp_id)? else {
        return Ok(None);
    };
    let Some(row) = caption_row(conn, command)? else {
        return Ok(None);
    };
    if row.tmp_id != tmp_id
        || !matches!(
            row.state,
            CaptionState::Committed | CaptionState::Accepted | CaptionState::OutcomeUnknown
        )
        || row.google_conversation_id.as_deref() != Some(google_conversation)
    {
        return Ok(None);
    }
    let id: Option<String> = conn
        .query_row(
            "SELECT message_id FROM commands WHERE command_id=? AND gateway_device_id=?",
            params![command.to_string(), device.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(None);
    };
    let id = parse(&id)?;
    let Some(message) = load_message(conn, id)? else {
        return Ok(None);
    };
    Ok(
        (message.direction == Direction::Outgoing
            && message.record.conversation_id == conversation)
            .then_some((command, id)),
    )
}

pub(crate) fn echo_identity_key(
    google_conversation: &str,
    google_message: &str,
) -> Result<String, Error> {
    Ok(format!(
        "rcs-media-echo:{}",
        json(&(google_conversation, google_message))?
    ))
}

/// A delivery/read notification belongs to one slot, not to the entire album.
pub(crate) fn apply_echo_receipt(
    conn: &Connection,
    ctx: &Ctx<'_>,
    command: CommandId,
    index: u32,
    message: MessageId,
    status: RcsProjectedStatus,
) -> Result<(bool, Option<RcsMessageStatus>), Error> {
    let key = format!("rcs-media-verified-receipt:{command}:{index}");
    let previous = get_meta(conn, &key)?
        .map(|value| value.parse::<u8>().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0);
    if status == RcsProjectedStatus::Failed {
        if previous >= 2 {
            return Ok((false, None));
        }
        conn.execute(
            "DELETE FROM metadata WHERE k=?",
            [confirmation_key(command, index)],
        )?;
        let ledger_changed = conn.execute(
            "UPDATE rcs_media_send_ledger SET state='outcome_unknown' WHERE command_id=? AND attachment_index=? AND state IN ('committed','accepted')",
            params![command.to_string(), index],
        )?;
        conn.execute(
            "DELETE FROM rcs_google_media_refs WHERE command_id=? AND attachment_index=?",
            params![command.to_string(), index],
        )?;
        let projection_changed = conn.execute(
            "INSERT INTO rcs_media_send_status(message_id,attachment_index,state,reason) VALUES(?,?, 'send_failed',NULL) ON CONFLICT(message_id,attachment_index) DO UPDATE SET state='send_failed',reason=NULL WHERE rcs_media_send_status.state IN ('sending','sent','outcome_unknown')",
            params![message.to_string(), index],
        )?;
        crate::duplicate_suppression::invalidate_for_message(conn, message)?;
        if projection_changed != 0 {
            enqueue_state_checkpoint(conn, ctx, message, index)?;
        }
        if next_attachment(conn, command)?.is_none() && !has_accepted_attachment(conn, command)? {
            refuse_pending_caption(conn, command)?;
        }
        return Ok((ledger_changed != 0 || projection_changed != 0, None));
    }
    let rank = match status {
        RcsProjectedStatus::Sending => return Ok((false, None)),
        RcsProjectedStatus::Failed => unreachable!("failed status settles above"),
        RcsProjectedStatus::Sent => 1,
        RcsProjectedStatus::Delivered => 2,
        RcsProjectedStatus::Read => 3,
    };
    let failed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_media_send_status WHERE message_id=? AND attachment_index=? AND state='send_failed')",
        params![message.to_string(), index],
        |row| row.get(0),
    )?;
    let receipt_changed = (!failed
        || matches!(
            status,
            RcsProjectedStatus::Delivered | RcsProjectedStatus::Read
        ))
        && rank > previous;
    if receipt_changed {
        set_meta(conn, &key, &rank.to_string())?;
        conn.execute(
            "DELETE FROM metadata WHERE k=?",
            [confirmation_key(command, index)],
        )?;
    }
    let ledger_changed = if failed && rank == 1 {
        0
    } else {
        conn.execute(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=? AND attachment_index=? AND state IN ('committed','outcome_unknown')",
            params![command.to_string(), index],
        )?
    };
    let mut changed = receipt_changed || ledger_changed != 0;
    if ledger_changed != 0 {
        conn.execute(
            "DELETE FROM rcs_google_media_refs WHERE command_id=? AND attachment_index=?",
            params![command.to_string(), index],
        )?;
    }
    if receipt_changed {
        let projection_changed = conn.execute("UPDATE rcs_media_send_status SET state='sent',reason=NULL WHERE message_id=? AND attachment_index=? AND (state IN ('sending','outcome_unknown') OR (state='send_failed' AND ? >= 2))", params![message.to_string(), index, rank])?;
        changed |= projection_changed != 0;
        if projection_changed != 0 {
            enqueue_state_checkpoint(conn, ctx, message, index)?;
        }
    }
    Ok((changed, aggregate_media_status(conn, command, message)?))
}

/// Applies a verified echo status update for the split outgoing caption of a media command.
pub(crate) fn apply_caption_echo_receipt(
    conn: &Connection,
    command: CommandId,
    message: MessageId,
    status: RcsProjectedStatus,
) -> Result<(bool, Option<RcsMessageStatus>), Error> {
    let key = caption_verified_receipt_key(command);
    let failed_key = caption_failed_key(command);
    let previous = get_meta(conn, &key)?
        .map(|value| value.parse::<u8>().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0);
    if status == RcsProjectedStatus::Failed {
        if previous >= 2 {
            return Ok((false, None));
        }
        conn.execute(
            "DELETE FROM metadata WHERE k=?",
            [caption_confirmation_key(command)],
        )?;
        let ledger_changed = conn.execute(
            "UPDATE rcs_media_caption_ledger SET state='outcome_unknown' WHERE command_id=? AND state IN ('committed','accepted')",
            params![command.to_string()],
        )?;
        let was_failed = get_meta(conn, &failed_key)?.is_some();
        if !was_failed {
            set_meta(conn, &failed_key, "1")?;
        }
        return Ok((
            ledger_changed != 0 || !was_failed,
            Some(RcsMessageStatus::Failed),
        ));
    }
    let rank = match status {
        RcsProjectedStatus::Sending => return Ok((false, None)),
        RcsProjectedStatus::Failed => unreachable!("failed status settles above"),
        RcsProjectedStatus::Sent => 1,
        RcsProjectedStatus::Delivered => 2,
        RcsProjectedStatus::Read => 3,
    };
    let failed = get_meta(conn, &failed_key)?.is_some();
    let receipt_changed = (!failed
        || matches!(
            status,
            RcsProjectedStatus::Delivered | RcsProjectedStatus::Read
        ))
        && rank > previous;
    if receipt_changed {
        set_meta(conn, &key, &rank.to_string())?;
        conn.execute(
            "DELETE FROM metadata WHERE k=?",
            [caption_confirmation_key(command)],
        )?;
        if failed && rank >= 2 {
            conn.execute("DELETE FROM metadata WHERE k=?", [&failed_key])?;
        }
    }
    let ledger_changed = if failed && rank == 1 {
        0
    } else {
        conn.execute(
            "UPDATE rcs_media_caption_ledger SET state='accepted' WHERE command_id=? AND state IN ('committed','outcome_unknown')",
            params![command.to_string()],
        )?
    };
    let changed = receipt_changed || ledger_changed != 0;
    Ok((changed, aggregate_media_status(conn, command, message)?))
}

fn aggregate_media_status(
    conn: &Connection,
    command: CommandId,
    message: MessageId,
) -> Result<Option<RcsMessageStatus>, Error> {
    let any_failed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_media_send_status WHERE message_id=? AND state='send_failed')",
        [message.to_string()],
        |row| row.get(0),
    )?;
    if any_failed || get_meta(conn, &caption_failed_key(command))?.is_some() {
        return Ok(None);
    }
    let mut minimum = 3;
    for row in ledger_rows(conn, command)? {
        let current = get_meta(
            conn,
            &format!(
                "rcs-media-verified-receipt:{command}:{}",
                row.attachment_index
            ),
        )?
        .map(|value| value.parse::<u8>().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0);
        minimum = minimum.min(current);
    }
    if let Some(caption) = caption_row(conn, command)? {
        if caption.state == CaptionState::Refused {
            return Ok(None);
        }
        let caption_rank = get_meta(conn, &caption_verified_receipt_key(command))?
            .map(|value| value.parse::<u8>().map_err(|_| Error::Database))
            .transpose()?
            .unwrap_or(0);
        minimum = minimum.min(caption_rank);
    }
    Ok(match minimum {
        1 => Some(RcsMessageStatus::Sent),
        2 => Some(RcsMessageStatus::Delivered),
        3 => Some(RcsMessageStatus::Read),
        _ => None,
    })
}

pub(crate) fn confirmation_key(command: CommandId, index: u32) -> String {
    format!("rcs-media-confirm:{command}:{index}")
}

pub(crate) fn caption_confirmation_key(command: CommandId) -> String {
    format!("rcs-media-caption-confirm:{command}")
}

pub(crate) fn caption_verified_receipt_key(command: CommandId) -> String {
    format!("rcs-media-caption-verified-receipt:{command}")
}

fn caption_failed_key(command: CommandId) -> String {
    format!("rcs-media-caption-failed:{command}")
}

pub(crate) fn ledger_rows(
    conn: &Connection,
    command_id: CommandId,
) -> Result<Vec<LedgerRow>, Error> {
    let mut query = conn.prepare(&format!(
        "SELECT {ROW_COLUMNS} FROM rcs_media_send_ledger WHERE command_id=? ORDER BY attachment_index"
    ))?;
    let raw = query
        .query_map(params![command_id.to_string()], raw_row)?
        .collect::<Result<Vec<_>, _>>()?;
    raw.into_iter().map(ledger_row).collect()
}

/// The lowest-index attachment that is not yet terminal. Sends run strictly in this order.
pub(crate) fn next_attachment(
    conn: &Connection,
    command_id: CommandId,
) -> Result<Option<LedgerRow>, Error> {
    conn.query_row(
        &format!(
            "SELECT {ROW_COLUMNS} FROM rcs_media_send_ledger WHERE command_id=? AND state NOT IN ({TERMINAL_SQL}) ORDER BY attachment_index LIMIT 1"
        ),
        params![command_id.to_string()],
        raw_row,
    )
    .optional()?
    .map(ledger_row)
    .transpose()
}

/// Returns whether the host must upload. An expired or missing local Google reference is reset
/// before it is exposed, so the coordinator cannot accidentally reuse it.
pub(crate) fn upload_required(
    tx: &Transaction<'_>,
    row: &LedgerRow,
    command_id: CommandId,
    now_ms: i64,
) -> Result<bool, Error> {
    if row.state != LedgerState::ReferenceReady {
        return Ok(true);
    }
    let fresh = row.uploaded_at_ms.is_some_and(|uploaded_at_ms| {
        uploaded_at_ms <= now_ms && now_ms - uploaded_at_ms < REFERENCE_MAX_AGE_MS
    }) && media_ref(tx, command_id, row.attachment_index)?.is_some();
    if fresh {
        return Ok(false);
    }
    set_state(
        tx,
        command_id,
        row.attachment_index,
        LedgerState::ReferenceReady,
        LedgerState::Pending,
    )?;
    tx.execute(
        "UPDATE rcs_media_send_ledger SET uploaded_at_ms=NULL WHERE command_id=? AND attachment_index=?",
        params![command_id.to_string(), i64::from(row.attachment_index)],
    )?;
    tx.execute(
        "DELETE FROM rcs_google_media_refs WHERE command_id=? AND attachment_index=?",
        params![command_id.to_string(), i64::from(row.attachment_index)],
    )?;
    Ok(true)
}

/// The Google media reference for this attachment, when one is held for the current upload.
pub(crate) fn media_ref(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<Option<String>, Error> {
    let bytes: Option<Vec<u8>> = conn
        .query_row(
            "SELECT media_ref FROM rcs_google_media_refs WHERE command_id=? AND attachment_index=?",
            params![command_id.to_string(), i64::from(attachment_index)],
            |row| row.get(0),
        )
        .optional()?;
    bytes
        .map(|bytes| String::from_utf8(bytes).map_err(|_| Error::Database))
        .transpose()
}

/// Decodes the exact Go media wire without issuing a permit. Preparation is advisory, so the row
/// must remain `reference_ready` until native begin has revalidated all route authority.
pub(crate) fn prepared_media(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<NativeRcsMedia, Error> {
    let row = require_next(conn, command_id, attachment_index)?;
    expect_state(&row, LedgerState::ReferenceReady)?;
    decode_media_ref(conn, command_id, attachment_index)
}

/// Rechecks that the immutable command attachment still owns the prepared ledger row.
pub(crate) fn require_prepared_attachment(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
    expected_attachment_id: AttachmentId,
) -> Result<(), Error> {
    let row = require_next(conn, command_id, attachment_index)?;
    if row.attachment_id != expected_attachment_id {
        return Err(Error::InvalidRequest("RCS media attachment changed"));
    }
    expect_state(&row, LedgerState::ReferenceReady)
}

/// Atomically consumes the prepared reference after native authority revalidation. The returned
/// tmp ID belongs to this attachment row, never to the command-wide text ledger.
pub(crate) fn issue_prepared_media(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    expected: &NativeRcsMedia,
    now_ms: i64,
) -> Result<(NativeRcsMedia, String), Error> {
    let row = require_next(tx, command_id, attachment_index)?;
    expect_state(&row, LedgerState::ReferenceReady)?;
    let media = decode_media_ref(tx, command_id, attachment_index)?;
    if &media != expected {
        return Err(Error::InvalidRequest("RCS media reference changed"));
    }
    if issue_permit(tx, command_id, attachment_index, now_ms)? != PermitDecision::Issued {
        return Err(Error::InvalidRequest("RCS media reupload required"));
    }
    Ok((
        media,
        row.tmp_id
            .ok_or(Error::InvalidRequest("RCS media tmp id"))?,
    ))
}

fn decode_media_ref(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<NativeRcsMedia, Error> {
    let reference = media_ref(conn, command_id, attachment_index)?
        .ok_or(Error::InvalidRequest("RCS media reference"))?;
    let reference: GoMediaReference = serde_json::from_str(&reference)
        .map_err(|_| Error::InvalidRequest("RCS media reference"))?;
    let key = STANDARD
        .decode(reference.key)
        .map_err(|_| Error::InvalidRequest("RCS media reference"))?;
    if key.len() != 32 {
        return Err(Error::InvalidRequest("RCS media reference"));
    }
    let media = NativeRcsMedia {
        media_id: reference.media_id,
        key,
        mime: reference.mime,
        size: reference.size,
        name: reference.name,
    };
    if media.media_id.is_empty()
        || media.key.len() != 32
        || !media::valid_media_type(&media.mime)
        || media.name.is_empty()
        || media.size == 0
        || media.size > MAX_ATTACHMENT_PLAINTEXT_BYTES
    {
        return Err(Error::InvalidRequest("RCS media reference"));
    }
    Ok(media)
}

#[cfg(test)]
pub(crate) fn issue_media(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    now_ms: i64,
) -> Result<NativeRcsMedia, Error> {
    let prepared = prepared_media(tx, command_id, attachment_index)?;
    issue_prepared_media(tx, command_id, attachment_index, &prepared, now_ms)
        .map(|(media, _)| media)
}

/// Exact gateway-local JSON emitted by Go's `json.Marshal(rcsMediaReference)`. Go serializes a
/// `[]byte` key as canonical padded base64; this DTO intentionally rejects numeric arrays and
/// unknown fields so only that private hand-off format is accepted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoMediaReference {
    media_id: String,
    key: String,
    mime: String,
    size: u64,
    name: String,
}

pub(crate) fn caption_row(
    conn: &Connection,
    command_id: CommandId,
) -> Result<Option<CaptionRow>, Error> {
    let raw: Option<(String, Option<i64>, String, Option<String>)> = conn
        .query_row(
            "SELECT state,permit_at_ms,tmp_id,google_conversation_id FROM rcs_media_caption_ledger WHERE command_id=?",
            params![command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    raw.map(|(state, permit_at_ms, tmp_id, google_conversation_id)| {
        Ok(CaptionRow {
            command_id,
            state: CaptionState::from_code(&state)?,
            permit_at_ms,
            tmp_id,
            google_conversation_id,
        })
    })
    .transpose()
}

pub(crate) fn has_accepted_attachment(
    conn: &Connection,
    command_id: CommandId,
) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1
            FROM rcs_media_send_ledger l
            LEFT JOIN commands c ON c.command_id = l.command_id
            LEFT JOIN rcs_media_send_status s
                ON s.message_id = c.message_id AND s.attachment_index = l.attachment_index
            WHERE l.command_id = ?
              AND l.state = 'accepted'
              AND (s.state IS NULL OR s.state NOT IN ('send_failed', 'outcome_unknown'))
        )",
        params![command_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

/// Caption is eligible only after every attachment is terminal, at least one attachment reached
/// `accepted`, and the caption row itself is still `pending`.
pub(crate) fn has_pending_caption(conn: &Connection, command_id: CommandId) -> Result<bool, Error> {
    let Some(row) = caption_row(conn, command_id)? else {
        return Ok(false);
    };
    if row.state != CaptionState::Pending {
        return Ok(false);
    }
    Ok(next_attachment(conn, command_id)?.is_none() && has_accepted_attachment(conn, command_id)?)
}

pub(crate) fn require_pending_caption(
    conn: &Connection,
    command_id: CommandId,
) -> Result<(), Error> {
    if has_pending_caption(conn, command_id)? {
        Ok(())
    } else {
        Err(Error::InvalidRequest("RCS media caption not ready"))
    }
}

pub(crate) fn refuse_pending_caption(
    conn: &Connection,
    command_id: CommandId,
) -> Result<bool, Error> {
    Ok(conn.execute(
        "UPDATE rcs_media_caption_ledger SET state='refused' WHERE command_id=? AND state='pending'",
        params![command_id.to_string()],
    )? > 0)
}

pub(crate) fn issue_caption_permit(
    tx: &Transaction<'_>,
    command_id: CommandId,
    google_conversation_id: &str,
    now_ms: i64,
) -> Result<String, Error> {
    require_pending_caption(tx, command_id)?;
    let row =
        caption_row(tx, command_id)?.ok_or(Error::InvalidRequest("RCS media caption not found"))?;
    let changed = tx.execute(
        "UPDATE rcs_media_caption_ledger SET state='permit_issued',permit_at_ms=?,google_conversation_id=? WHERE command_id=? AND state='pending'",
        params![now_ms, google_conversation_id, command_id.to_string()],
    )?;
    if changed != 1 {
        return Err(Error::InvalidRequest("RCS media caption state"));
    }
    Ok(row.tmp_id)
}

pub(crate) fn record_caption_commit(
    tx: &Transaction<'_>,
    command_id: CommandId,
) -> Result<(), Error> {
    let row =
        caption_row(tx, command_id)?.ok_or(Error::InvalidRequest("RCS media caption not found"))?;
    if row.state != CaptionState::PermitIssued {
        return Err(Error::InvalidRequest("RCS media caption state"));
    }
    set_caption_state(
        tx,
        command_id,
        CaptionState::PermitIssued,
        CaptionState::Committed,
    )
}

pub(crate) fn record_caption_outcome(
    tx: &Transaction<'_>,
    command_id: CommandId,
    code: &str,
    at_ms: i64,
) -> Result<CaptionOutcomeReport, Error> {
    if at_ms < 0 {
        return Err(Error::InvalidRequest("RCS media caption time"));
    }
    if code.is_empty() {
        return Err(Error::InvalidRequest("RCS media caption outcome"));
    }
    let row =
        caption_row(tx, command_id)?.ok_or(Error::InvalidRequest("RCS media caption not found"))?;
    match (row.state, code) {
        (CaptionState::Accepted, _) | (CaptionState::OutcomeUnknown, _) => {
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: None,
                clear_confirmation: false,
                emit_message_failed: false,
            })
        }
        (CaptionState::Refused, "members_changed" | "rejected") => Ok(CaptionOutcomeReport {
            set_confirmation_at_ms: None,
            clear_confirmation: false,
            emit_message_failed: false,
        }),
        (CaptionState::Refused, _) => Err(Error::InvalidRequest("RCS media caption state")),
        (CaptionState::Committed, "ok") => {
            set_caption_state(
                tx,
                command_id,
                CaptionState::Committed,
                CaptionState::Accepted,
            )?;
            let permit_at_ms = row.permit_at_ms.ok_or(Error::Database)?;
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: Some(permit_at_ms),
                clear_confirmation: false,
                emit_message_failed: false,
            })
        }
        (CaptionState::Committed, "members_changed" | "rejected") => {
            set_caption_state(
                tx,
                command_id,
                CaptionState::Committed,
                CaptionState::Refused,
            )?;
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: None,
                clear_confirmation: true,
                emit_message_failed: has_accepted_attachment(tx, command_id)?,
            })
        }
        (CaptionState::Committed, _) => {
            set_caption_state(
                tx,
                command_id,
                CaptionState::Committed,
                CaptionState::OutcomeUnknown,
            )?;
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: None,
                clear_confirmation: true,
                emit_message_failed: false,
            })
        }
        (CaptionState::PermitIssued, "ok") => {
            Err(Error::InvalidRequest("RCS media caption outcome"))
        }
        (CaptionState::PermitIssued, "members_changed" | "rejected") => {
            set_caption_state(
                tx,
                command_id,
                CaptionState::PermitIssued,
                CaptionState::Refused,
            )?;
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: None,
                clear_confirmation: true,
                emit_message_failed: has_accepted_attachment(tx, command_id)?,
            })
        }
        (CaptionState::PermitIssued, _) => {
            set_caption_state(
                tx,
                command_id,
                CaptionState::PermitIssued,
                CaptionState::OutcomeUnknown,
            )?;
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: None,
                clear_confirmation: true,
                emit_message_failed: false,
            })
        }
        (CaptionState::Pending, "members_changed" | "rejected") => {
            set_caption_state(tx, command_id, CaptionState::Pending, CaptionState::Refused)?;
            Ok(CaptionOutcomeReport {
                set_confirmation_at_ms: None,
                clear_confirmation: true,
                emit_message_failed: has_accepted_attachment(tx, command_id)?,
            })
        }
        (CaptionState::Pending, _) => Err(Error::InvalidRequest("RCS media caption state")),
    }
}

fn set_caption_state(
    tx: &Transaction<'_>,
    command_id: CommandId,
    from: CaptionState,
    to: CaptionState,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE rcs_media_caption_ledger SET state=? WHERE command_id=? AND state=?",
        params![to.code(), command_id.to_string(), from.code()],
    )?;
    if changed == 1 {
        Ok(())
    } else {
        Err(Error::InvalidRequest("RCS media caption state"))
    }
}

pub(crate) fn mark_uploading(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<(), Error> {
    let row = require_next(tx, command_id, attachment_index)?;
    expect_state(&row, LedgerState::Pending)?;
    set_state(
        tx,
        command_id,
        attachment_index,
        LedgerState::Pending,
        LedgerState::Uploading,
    )
}

/// Stores the Google reference after a completed upload. The reference lives only in this row.
pub(crate) fn mark_reference_ready(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    media_ref: &str,
    uploaded_at_ms: i64,
) -> Result<(), Error> {
    if media_ref.is_empty() || media_ref.len() > MAX_MEDIA_REF_BYTES || uploaded_at_ms < 0 {
        return Err(Error::InvalidRequest("RCS media reference"));
    }
    let row = require_next(tx, command_id, attachment_index)?;
    expect_state(&row, LedgerState::Uploading)?;
    set_state(
        tx,
        command_id,
        attachment_index,
        LedgerState::Uploading,
        LedgerState::ReferenceReady,
    )?;
    tx.execute(
        "UPDATE rcs_media_send_ledger SET uploaded_at_ms=? WHERE command_id=? AND attachment_index=?",
        params![
            uploaded_at_ms,
            command_id.to_string(),
            i64::from(attachment_index)
        ],
    )?;
    tx.execute(
        "INSERT INTO rcs_google_media_refs(command_id,attachment_index,media_ref) VALUES(?,?,?) ON CONFLICT(command_id,attachment_index) DO UPDATE SET media_ref=excluded.media_ref",
        params![
            command_id.to_string(),
            i64::from(attachment_index),
            media_ref.as_bytes()
        ],
    )?;
    Ok(())
}

/// Issues the single-use permit only for a fresh reference. A stale reference returns the row to
/// `pending`, so the caller re-uploads before any permit exists.
pub(crate) fn issue_permit(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    now_ms: i64,
) -> Result<PermitDecision, Error> {
    let row = require_next(tx, command_id, attachment_index)?;
    expect_state(&row, LedgerState::ReferenceReady)?;
    let uploaded_at_ms = row.uploaded_at_ms.ok_or(Error::Database)?;
    let age_ms = now_ms
        .checked_sub(uploaded_at_ms)
        .ok_or(Error::InvalidRequest("RCS media clock"))?;
    if !(0..REFERENCE_MAX_AGE_MS).contains(&age_ms) {
        reset_to_pending(
            tx,
            command_id,
            attachment_index,
            LedgerState::ReferenceReady,
        )?;
        return Ok(PermitDecision::ReuploadRequired);
    }
    set_state(
        tx,
        command_id,
        attachment_index,
        LedgerState::ReferenceReady,
        LedgerState::PermitIssued,
    )?;
    tx.execute(
        "UPDATE rcs_media_send_ledger SET permit_at_ms=? WHERE command_id=? AND attachment_index=?",
        params![now_ms, command_id.to_string(), i64::from(attachment_index)],
    )?;
    Ok(PermitDecision::Issued)
}

pub(crate) fn record_commit(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<(), Error> {
    let row = require_next(tx, command_id, attachment_index)?;
    expect_state(&row, LedgerState::PermitIssued)?;
    set_state(
        tx,
        command_id,
        attachment_index,
        LedgerState::PermitIssued,
        LedgerState::Committed,
    )
}

/// Whether `attachment_index` is the command's next unfinished attachment and its upload is not yet
/// authorized (the row is still `Pending`).
pub(crate) fn is_next_pending_attachment(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<bool, Error> {
    Ok(matches!(
        next_attachment(conn, command_id)?,
        Some(row) if row.attachment_index == attachment_index && row.state == LedgerState::Pending
    ))
}

/// Records the result of the current attachment's send attempt.
///
/// `ok` is success only after commit. Any other committed result is `outcome_unknown`. A permit
/// without commit refuses on the explicit refusal codes and is `outcome_unknown` otherwise. Upload-
/// stage transient codes return the row to `pending`. `members_changed` refuses every later
/// attachment of the command as well.
pub(crate) fn record_outcome(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    code: &str,
) -> Result<OutcomeReport, Error> {
    // The outer media coordinator also reports definite early refusals/unknown results.
    // If the admitted native handle already settled the same result, do not touch the next slot.
    if let Some(row) = ledger_rows(tx, command_id)?
        .into_iter()
        .find(|row| row.attachment_index == attachment_index)
    {
        if row.state == LedgerState::Accepted {
            decide_outcome(LedgerState::Committed, code)?;
            return Ok(OutcomeReport {
                sync: RcsMediaSyncState::Sending,
                reason: None,
                refused_indexes: vec![],
                publish_current: false,
                caption_refused_with_accepted_attachment: false,
            });
        }
        if row.state == LedgerState::OutcomeUnknown && code == "ok" {
            return Ok(OutcomeReport {
                sync: RcsMediaSyncState::OutcomeUnknown,
                reason: None,
                refused_indexes: vec![],
                publish_current: false,
                caption_refused_with_accepted_attachment: false,
            });
        }
        if row.state == LedgerState::OutcomeUnknown
            && failed_projection(tx, command_id, attachment_index)?
        {
            decide_outcome(LedgerState::Committed, code)?;
            let mut caption_refused_with_accepted_attachment = false;
            let refused_indexes = if code == "members_changed" {
                let (indexes, caption_refused) =
                    refuse_remaining_unattempted(tx, command_id, attachment_index)?;
                caption_refused_with_accepted_attachment =
                    caption_refused && has_accepted_attachment(tx, command_id)?;
                indexes
            } else {
                Vec::new()
            };
            return Ok(OutcomeReport {
                sync: RcsMediaSyncState::SendFailed,
                reason: None,
                refused_indexes,
                publish_current: false,
                caption_refused_with_accepted_attachment,
            });
        }
        let sync = match (row.state, code) {
            (LedgerState::OutcomeUnknown, "outcome_unknown" | "members_changed") => {
                Some(RcsMediaSyncState::OutcomeUnknown)
            }
            (LedgerState::Refused, "members_changed") => Some(RcsMediaSyncState::MembersChanged),
            _ => None,
        };
        if let Some(sync) = sync {
            let caption_refused_with_accepted_attachment = if code == "members_changed" {
                refuse_pending_caption(tx, command_id)? && has_accepted_attachment(tx, command_id)?
            } else {
                false
            };
            return Ok(OutcomeReport {
                sync,
                reason: None,
                refused_indexes: vec![],
                publish_current: false,
                caption_refused_with_accepted_attachment,
            });
        }
    }
    let row = require_next(tx, command_id, attachment_index)?;
    let (mut next, refuses_rest) = decide_outcome(row.state, code)?;
    let retry_capped = next == LedgerState::Pending
        && count_upload_failure(tx, command_id, attachment_index)?
            >= MAX_PRE_PERMIT_UPLOAD_FAILURES;
    if retry_capped {
        next = LedgerState::Refused;
    }
    if next == LedgerState::Pending {
        reset_to_pending(tx, command_id, attachment_index, row.state)?;
    } else {
        set_state(tx, command_id, attachment_index, row.state, next)?;
        if next.is_terminal() {
            delete_ref(tx, command_id, attachment_index)?;
        }
    }
    let mut refused_indexes = Vec::new();
    let mut caption_refused = false;
    if refuses_rest {
        let (indexes, refused) = refuse_remaining_unattempted(tx, command_id, attachment_index)?;
        refused_indexes = indexes;
        caption_refused |= refused;
    }
    if next.is_terminal()
        && next_attachment(tx, command_id)?.is_none()
        && !has_accepted_attachment(tx, command_id)?
    {
        caption_refused |= refuse_pending_caption(tx, command_id)?;
    }
    let caption_refused_with_accepted_attachment =
        caption_refused && has_accepted_attachment(tx, command_id)?;
    let members_changed = code == "members_changed";
    let sync = match next {
        LedgerState::Accepted => RcsMediaSyncState::Sending,
        LedgerState::OutcomeUnknown => RcsMediaSyncState::OutcomeUnknown,
        LedgerState::Refused if members_changed => RcsMediaSyncState::MembersChanged,
        LedgerState::Refused => RcsMediaSyncState::NotSent,
        _ => RcsMediaSyncState::Sending,
    };
    let reason = match sync {
        RcsMediaSyncState::NotSent if retry_capped => Some(RcsMediaNotSentReason::Failed),
        RcsMediaSyncState::NotSent => not_sent_reason(code),
        _ => None,
    };
    Ok(OutcomeReport {
        sync,
        reason,
        refused_indexes,
        publish_current: next != LedgerState::Accepted,
        caption_refused_with_accepted_attachment,
    })
}

fn failed_projection(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_media_send_status s JOIN commands c ON c.message_id=s.message_id WHERE c.command_id=? AND s.attachment_index=? AND s.state='send_failed')",
        params![command_id.to_string(), i64::from(attachment_index)],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

/// Backfill only legacy sends whose first media slot never obtained send authority.
pub(crate) fn backfill_legacy_captions(tx: &Transaction<'_>) -> Result<(), Error> {
    let rows = tx.prepare(
        "SELECT c.command_id,c.payload FROM command_ledger c \
         JOIN rcs_media_send_ledger l ON l.command_id=c.command_id AND l.attachment_index=0 \
         WHERE c.historical=0 AND c.retired=0 AND l.permit_at_ms IS NULL \
         AND l.state IN ('pending','uploading','reference_ready') \
         AND NOT EXISTS(SELECT 1 FROM rcs_media_caption_ledger cap WHERE cap.command_id=c.command_id) \
         AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.command_id=c.command_id)",
    )?
    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
    .collect::<Result<Vec<_>, _>>()?;
    for (command, payload) in rows {
        let message: MessagePayload = decode(payload.as_bytes())?;
        if !message.body.is_empty() && message.body.len() <= MAX_RCS_TEXT_BYTES {
            tx.execute(
                "INSERT OR IGNORE INTO rcs_media_caption_ledger(command_id,state,tmp_id) VALUES(?,'pending',?)",
                params![command, uuid::Uuid::new_v4().to_string()],
            )?;
        }
    }
    Ok(())
}

/// Crash recovery, run once when the gateway opens its database and never during a live pass:
/// upload-stage rows retry from `pending`, a permit or commit without a recorded outcome becomes
/// `outcome_unknown`, and every held Google reference is dropped.
pub(crate) fn recover_interrupted(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.execute(
        "UPDATE rcs_media_send_ledger SET state='pending', uploaded_at_ms=NULL WHERE state IN ('uploading','reference_ready')",
        [],
    )?;
    tx.execute(
        "UPDATE rcs_media_send_ledger SET state='outcome_unknown' WHERE state IN ('permit_issued','committed')",
        [],
    )?;
    tx.execute("DELETE FROM rcs_google_media_refs", [])?;
    tx.execute(
        "UPDATE rcs_media_caption_ledger SET state='outcome_unknown' WHERE state IN ('permit_issued','committed')",
        [],
    )?;
    tx.execute(
        &format!(
            "UPDATE rcs_media_caption_ledger SET state='refused' WHERE state='pending' \
             AND NOT EXISTS(SELECT 1 FROM rcs_media_send_ledger l WHERE l.command_id=rcs_media_caption_ledger.command_id AND l.state NOT IN ({TERMINAL_SQL})) \
             AND NOT EXISTS(\
                 SELECT 1 FROM rcs_media_send_ledger l \
                 LEFT JOIN commands c ON c.command_id=l.command_id \
                 LEFT JOIN rcs_media_send_status s ON s.message_id=c.message_id AND s.attachment_index=l.attachment_index \
                 WHERE l.command_id=rcs_media_caption_ledger.command_id \
                   AND l.state='accepted' \
                   AND (s.state IS NULL OR s.state NOT IN ('send_failed','outcome_unknown'))\
             )"
        ),
        [],
    )?;
    Ok(())
}

fn decide_outcome(state: LedgerState, code: &str) -> Result<(LedgerState, bool), Error> {
    use LedgerState as S;
    Ok(match (state, code) {
        (S::Committed, "ok") => (S::Accepted, false),
        (S::Committed, "members_changed") => (S::OutcomeUnknown, true),
        (
            S::Committed,
            "failed" | "busy" | "expired" | "unknown" | "outcome_unknown" | "not_allowed_mime"
            | "too_large" | "rejected",
        ) => (S::OutcomeUnknown, false),
        (S::PermitIssued, "members_changed") => (S::Refused, true),
        (S::PermitIssued, "not_allowed_mime" | "too_large" | "rejected") => (S::Refused, false),
        (S::PermitIssued, "failed" | "busy" | "expired" | "unknown" | "outcome_unknown") => {
            (S::OutcomeUnknown, false)
        }
        (S::Pending | S::Uploading | S::ReferenceReady, "members_changed") => (S::Refused, true),
        (
            S::Pending | S::Uploading | S::ReferenceReady,
            "not_allowed_mime" | "too_large" | "rejected",
        ) => (S::Refused, false),
        (
            S::Pending | S::Uploading | S::ReferenceReady,
            "failed" | "busy" | "expired" | "unknown",
        ) => (S::Pending, false),
        _ => return Err(Error::InvalidRequest("RCS media outcome")),
    })
}

/// Counts one more failed pre-permit upload attempt and returns the new total.
fn count_upload_failure(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<i64, Error> {
    tx.execute(
        "UPDATE rcs_media_send_ledger SET upload_failures=MIN(upload_failures+1,3) WHERE command_id=? AND attachment_index=?",
        params![command_id.to_string(), i64::from(attachment_index)],
    )?;
    tx.query_row(
        "SELECT upload_failures FROM rcs_media_send_ledger WHERE command_id=? AND attachment_index=?",
        params![command_id.to_string(), i64::from(attachment_index)],
        |row| row.get(0),
    )
    .map_err(Error::from)
}

fn not_sent_reason(code: &str) -> Option<RcsMediaNotSentReason> {
    match code {
        "not_allowed_mime" => Some(RcsMediaNotSentReason::NotAllowedMime),
        "too_large" => Some(RcsMediaNotSentReason::TooLarge),
        "rejected" => Some(RcsMediaNotSentReason::Rejected),
        _ => None,
    }
}

fn refuse_remaining_unattempted(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<(Vec<u32>, bool), Error> {
    let mut query = tx.prepare(
        "SELECT attachment_index FROM rcs_media_send_ledger WHERE command_id=? AND attachment_index>? AND state IN ('pending','uploading','reference_ready','permit_issued') ORDER BY attachment_index",
    )?;
    let indexes = query
        .query_map(
            params![command_id.to_string(), i64::from(attachment_index)],
            |row| row.get::<_, i64>(0),
        )?
        .map(|index| -> Result<u32, Error> { u32::try_from(index?).map_err(|_| Error::Database) })
        .collect::<Result<Vec<_>, Error>>()?;
    drop(query);
    tx.execute(
        "UPDATE rcs_media_send_ledger SET state='refused' WHERE command_id=? AND attachment_index>? AND state IN ('pending','uploading','reference_ready','permit_issued')",
        params![command_id.to_string(), i64::from(attachment_index)],
    )?;
    tx.execute(
        "DELETE FROM rcs_google_media_refs WHERE command_id=? AND attachment_index>? AND EXISTS(SELECT 1 FROM rcs_media_send_ledger l WHERE l.command_id=rcs_google_media_refs.command_id AND l.attachment_index=rcs_google_media_refs.attachment_index AND l.state='refused')",
        params![command_id.to_string(), i64::from(attachment_index)],
    )?;
    let caption_refused = refuse_pending_caption(tx, command_id)?;
    Ok((indexes, caption_refused))
}

fn raw_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

type RawRow = (
    i64,
    String,
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

fn ledger_row(raw: RawRow) -> Result<LedgerRow, Error> {
    Ok(LedgerRow {
        attachment_index: u32::try_from(raw.0).map_err(|_| Error::Database)?,
        attachment_id: parse(&raw.1)?,
        state: LedgerState::from_code(&raw.2)?,
        uploaded_at_ms: raw.3,
        permit_at_ms: raw.4,
        tmp_id: raw.5,
    })
}

/// Only the lowest open attachment may transition; a later index never overtakes an earlier one.
fn require_next(
    conn: &Connection,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<LedgerRow, Error> {
    match next_attachment(conn, command_id)? {
        Some(row) if row.attachment_index == attachment_index => Ok(row),
        Some(_) => Err(Error::InvalidRequest("RCS media attachment order")),
        None => Err(Error::InvalidRequest("RCS media command closed")),
    }
}

fn expect_state(row: &LedgerRow, expected: LedgerState) -> Result<(), Error> {
    if row.state == expected {
        Ok(())
    } else {
        Err(Error::InvalidRequest("RCS media state"))
    }
}

/// Compare-and-set: the row must still be in `from`, so a stale caller cannot skip a state.
fn set_state(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    from: LedgerState,
    to: LedgerState,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE rcs_media_send_ledger SET state=? WHERE command_id=? AND attachment_index=? AND state=?",
        params![
            to.code(),
            command_id.to_string(),
            i64::from(attachment_index),
            from.code()
        ],
    )?;
    if changed == 1 {
        Ok(())
    } else {
        Err(Error::InvalidRequest("RCS media state"))
    }
}

fn reset_to_pending(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
    from: LedgerState,
) -> Result<(), Error> {
    set_state(tx, command_id, attachment_index, from, LedgerState::Pending)?;
    tx.execute(
        "UPDATE rcs_media_send_ledger SET uploaded_at_ms=NULL WHERE command_id=? AND attachment_index=?",
        params![command_id.to_string(), i64::from(attachment_index)],
    )?;
    delete_ref(tx, command_id, attachment_index)
}

fn delete_ref(
    tx: &Transaction<'_>,
    command_id: CommandId,
    attachment_index: u32,
) -> Result<(), Error> {
    tx.execute(
        "DELETE FROM rcs_google_media_refs WHERE command_id=? AND attachment_index=?",
        params![command_id.to_string(), i64::from(attachment_index)],
    )?;
    Ok(())
}

/// The canonical identity of a demand's index list, used for compaction and dedup.
pub(crate) fn index_key(indexes: &[u32]) -> String {
    indexes
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn load_message(
    conn: &Connection,
    message_id: MessageId,
) -> Result<Option<MessagePayload>, Error> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM messages WHERE id=?",
            params![message_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    payload
        .map(|payload| decode(payload.as_bytes()))
        .transpose()
}

/// Trusted-native-host download work. `media_ref` is intentionally redacted from Debug and is
/// never suitable for a renderer, sync payload, or log.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingReceiveTask {
    pub message_id: MessageId,
    pub attachment_index: u32,
    pub source_gateway_id: DeviceId,
    pub media_ref: String,
    pub media_type: String,
    pub display_name: String,
    pub plaintext_bytes: u64,
    pub state: RcsMediaSyncState,
}

/// A local-only pre-download decision. This deliberately is not a hosted reservation: ciphertext
/// does not exist until after the Go download has completed and core has encrypted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiveDownloadAdmission {
    Held { token: String },
    ExistingPrepared { attachment_id: AttachmentId },
    TooLarge,
    QuotaFull,
    CapacityUnavailable,
}

/// Sanitized receive placeholder for desktop and other renderer-facing adapters. It contains no
/// Google reference, file key, or native-only admission state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsMediaReceiveView {
    pub message_id: MessageId,
    pub attachment_index: u32,
    pub placeholder_id: String,
    pub media_type: String,
    pub display_name: String,
    pub plaintext_bytes: u64,
    pub state: RcsMediaSyncState,
    pub attachment_id: Option<AttachmentId>,
}

pub(crate) fn receive_view(
    conn: &Connection,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<Option<RcsMediaReceiveView>, Error> {
    conn.query_row(
        "SELECT r.media_type,r.display_name,r.plaintext_bytes,r.state,r.attachment_id FROM rcs_media_receive r WHERE r.message_id=? AND r.attachment_index=? AND r.media_type IS NOT NULL AND r.display_name IS NOT NULL AND r.plaintext_bytes IS NOT NULL",
        params![message_id.to_string(), i64::from(attachment_index)],
        |row| decode_receive_view(row, message_id, attachment_index),
    ).optional().map_err(Into::into)
}

fn decode_receive_view(
    row: &rusqlite::Row<'_>,
    message_id: MessageId,
    attachment_index: u32,
) -> rusqlite::Result<RcsMediaReceiveView> {
    let state: String = row.get(3)?;
    let state = match state.as_str() {
        "downloading" => RcsMediaSyncState::Downloading,
        "stored" => RcsMediaSyncState::Stored,
        "too_large" => RcsMediaSyncState::TooLarge,
        "quota_full" => RcsMediaSyncState::QuotaFull,
        "failed" => RcsMediaSyncState::Failed,
        "expired" => RcsMediaSyncState::Expired,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let attachment_id = row
        .get::<_, Option<String>>(4)?
        .map(|value| value.parse().map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()?;
    Ok(RcsMediaReceiveView {
        message_id,
        attachment_index,
        placeholder_id: format!("{message_id}:{attachment_index}"),
        media_type: row.get(0)?,
        display_name: row.get(1)?,
        plaintext_bytes: u64::try_from(row.get::<_, i64>(2)?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        state,
        attachment_id,
    })
}

pub(crate) fn receive_views(
    conn: &Connection,
    message_id: MessageId,
) -> Result<Vec<RcsMediaReceiveView>, Error> {
    let mut statement = conn.prepare_cached(
        "SELECT r.media_type,r.display_name,r.plaintext_bytes,r.state,r.attachment_id,r.attachment_index FROM rcs_media_receive r WHERE r.message_id=? AND r.attachment_index>=0 AND r.attachment_index<=? AND r.attachment_index=CAST(r.attachment_index AS INTEGER) AND r.media_type IS NOT NULL AND r.display_name IS NOT NULL AND r.plaintext_bytes IS NOT NULL ORDER BY r.attachment_index ASC",
    )?;
    let rows = statement.query_map(
        params![message_id.to_string(), MAX_RCS_MEDIA_ATTACHMENTS as i64],
        |row| decode_receive_view(row, message_id, row.get(5)?),
    )?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub(crate) fn receive_views_batch(
    conn: &Connection,
    message_ids: &[MessageId],
) -> Result<std::collections::HashMap<MessageId, Vec<RcsMediaReceiveView>>, Error> {
    let mut out = std::collections::HashMap::new();
    if message_ids.is_empty() {
        return Ok(out);
    }
    let ids: Vec<String> = message_ids.iter().map(ToString::to_string).collect();
    let ids_json = serde_json::to_string(&ids).map_err(|_| Error::Database)?;
    let mut statement = conn.prepare_cached(
        "SELECT r.media_type,r.display_name,r.plaintext_bytes,r.state,r.attachment_id,r.attachment_index,r.message_id FROM rcs_media_receive r WHERE r.message_id IN (SELECT value FROM json_each(?1)) AND r.attachment_index>=0 AND r.attachment_index<=?2 AND r.attachment_index=CAST(r.attachment_index AS INTEGER) AND r.media_type IS NOT NULL AND r.display_name IS NOT NULL AND r.plaintext_bytes IS NOT NULL ORDER BY r.message_id ASC, r.attachment_index ASC",
    )?;
    let rows = statement.query_map(params![ids_json, MAX_RCS_MEDIA_ATTACHMENTS as i64], |row| {
        let msg_str: String = row.get(6)?;
        let message_id: MessageId = msg_str.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let view = decode_receive_view(row, message_id, row.get(5)?)?;
        Ok((message_id, view))
    })?;
    for row in rows {
        let (message_id, view) = row?;
        out.entry(message_id).or_insert_with(Vec::new).push(view);
    }
    Ok(out)
}

fn receive_metadata(
    conn: &Connection,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<Option<RcsMediaSlotMetadata>, Error> {
    conn.query_row(
        "SELECT media_type,display_name,plaintext_bytes FROM rcs_media_receive WHERE message_id=? AND attachment_index=?",
        params![message_id.to_string(), i64::from(attachment_index)],
        |row| {
            let plaintext_bytes: Option<i64> = row.get(2)?;
            match (row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?, plaintext_bytes) {
                (Some(media_type), Some(display_name), Some(plaintext_bytes)) => Ok(Some(RcsMediaSlotMetadata {
                    media_type,
                    display_name,
                    plaintext_bytes: u64::try_from(plaintext_bytes).map_err(|_| rusqlite::Error::InvalidQuery)?,
                })),
                (None, None, None) => Ok(None),
                _ => Err(rusqlite::Error::InvalidQuery),
            }
        },
    )
    .optional()
    .map(|metadata| metadata.flatten())
    .map_err(Into::into)
}

fn admission_bytes(plaintext_bytes: u64) -> u64 {
    // PPSS v1: 5-byte magic + 24-byte header + 21-byte final frame. Each read adds
    // a 17-byte tag and a 4-byte length. Even one-byte short reads fit this bound;
    // encryption also enforces the global ciphertext cap before publishing.
    plaintext_bytes
        .saturating_mul(22)
        .saturating_add(50)
        .min(MAX_ATTACHMENT_CIPHERTEXT_BYTES)
}

fn local_receive_usage(tx: &Transaction<'_>) -> Result<u64, Error> {
    tx.query_row(
        "SELECT COALESCE(SUM(CASE WHEN l.prepared_attachment_id IS NULL THEN l.admission_bytes ELSE a.ciphertext_bytes END),0) FROM rcs_media_receive_local l JOIN rcs_media_receive r USING(message_id,attachment_index) LEFT JOIN attachments a ON a.attachment_id=l.prepared_attachment_id WHERE r.state!='stored'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .and_then(|value| u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, value)))
    .map_err(Into::into)
}

pub(crate) fn admit_receive_download(
    tx: &Transaction<'_>,
    device_id: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
    available_bytes: Option<u64>,
) -> Result<ReceiveDownloadAdmission, Error> {
    let row: Option<(String, String, i64, Option<String>, i64)> = tx
        .query_row(
            "SELECT l.source_gateway_id,r.state,l.plaintext_bytes,l.prepared_attachment_id,l.admission_bytes FROM rcs_media_receive_local l JOIN rcs_media_receive r USING(message_id,attachment_index) WHERE l.message_id=? AND l.attachment_index=?",
            params![message_id.to_string(), i64::from(attachment_index)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    let Some((
        source_gateway_id,
        state,
        plaintext_bytes,
        prepared_attachment_id,
        previous_admission,
    )) = row
    else {
        return Err(Error::NotFound);
    };
    if source_gateway_id != device_id.to_string()
        || !matches!(state.as_str(), "downloading" | "failed" | "quota_full")
    {
        return Err(Error::InvalidRequest("RCS receive download is not allowed"));
    }
    if let Some(attachment_id) = prepared_attachment_id {
        consume_receive_demand(tx, device_id, message_id, attachment_index)?;
        return attachment_id
            .parse()
            .map(|attachment_id| ReceiveDownloadAdmission::ExistingPrepared { attachment_id })
            .map_err(|_| Error::Database);
    }
    let Some(available_bytes) = available_bytes else {
        return Ok(ReceiveDownloadAdmission::CapacityUnavailable);
    };
    let plaintext_bytes = u64::try_from(plaintext_bytes).map_err(|_| Error::Database)?;
    if plaintext_bytes > MAX_ATTACHMENT_PLAINTEXT_BYTES {
        return Ok(ReceiveDownloadAdmission::TooLarge);
    }
    let required = admission_bytes(plaintext_bytes);
    let usage = local_receive_usage(tx)?
        .saturating_sub(u64::try_from(previous_admission).map_err(|_| Error::Database)?);
    if available_bytes < required {
        let minimum = plaintext_bytes
            + 50
            + plaintext_bytes.div_ceil(peppy_crypto::STREAM_CHUNK_BYTES as u64) * 21;
        return Ok(if available_bytes < minimum {
            ReceiveDownloadAdmission::QuotaFull
        } else {
            ReceiveDownloadAdmission::CapacityUnavailable
        });
    }
    if usage.saturating_add(required) > RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES {
        return Ok(ReceiveDownloadAdmission::CapacityUnavailable);
    }
    let token = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "UPDATE rcs_media_receive_local SET admission_bytes=?,admission_token=? WHERE message_id=? AND attachment_index=?",
        params![to_i64(required)?, token, message_id.to_string(), i64::from(attachment_index)],
    )?;
    consume_receive_demand(tx, device_id, message_id, attachment_index)?;
    Ok(ReceiveDownloadAdmission::Held { token })
}

fn consume_receive_demand(
    conn: &Connection,
    device_id: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM rcs_media_retry_demand WHERE message_id=? AND attachment_index=? AND source_gateway_id=?",
        params![message_id.to_string(), i64::from(attachment_index), device_id.to_string()],
    )?;
    Ok(())
}

pub(crate) struct ReceiveImportDetails {
    pub media_type: String,
    pub display_name: String,
    pub admission_bytes: u64,
}

pub(crate) fn receive_import_details(
    conn: &Connection,
    message_id: MessageId,
    attachment_index: u32,
    token: &str,
) -> Result<Option<ReceiveImportDetails>, Error> {
    conn.query_row(
        "SELECT media_type,display_name,admission_bytes FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=? AND admission_token=? AND prepared_attachment_id IS NULL",
        params![message_id.to_string(), i64::from(attachment_index), token],
        |row| Ok(ReceiveImportDetails { media_type: row.get(0)?, display_name: row.get(1)?, admission_bytes: u64::try_from(row.get::<_, i64>(2)?).map_err(|_| rusqlite::Error::InvalidQuery)? }),
    ).optional().map_err(Into::into)
}

pub(crate) fn resize_receive_admission(
    tx: &Transaction<'_>,
    message_id: MessageId,
    attachment_index: u32,
    token: &str,
    actual_bytes: u64,
) -> Result<Option<ReceiveImportDetails>, Error> {
    let details = receive_import_details(tx, message_id, attachment_index, token)?
        .ok_or(Error::InvalidRequest("RCS receive admission is not held"))?;
    let required = admission_bytes(actual_bytes);
    let usage = local_receive_usage(tx)?.saturating_sub(details.admission_bytes);
    if usage.saturating_add(required) > RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES {
        tx.execute(
            "INSERT OR IGNORE INTO rcs_media_retry_demand(message_id,attachment_index,source_gateway_id) SELECT message_id,attachment_index,source_gateway_id FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=? AND admission_token=?",
            params![message_id.to_string(), i64::from(attachment_index), token],
        )?;
        tx.execute(
            "UPDATE rcs_media_receive_local SET admission_bytes=0 WHERE message_id=? AND attachment_index=? AND admission_token=?",
            params![message_id.to_string(), i64::from(attachment_index), token],
        )?;
        return Ok(None);
    }
    if required > details.admission_bytes {
        tx.execute(
            "UPDATE rcs_media_receive_local SET admission_bytes=? WHERE message_id=? AND attachment_index=? AND admission_token=?",
            params![to_i64(required)?, message_id.to_string(), i64::from(attachment_index), token],
        )?;
    }
    Ok(Some(details))
}

pub(crate) fn bind_prepared_receive_attachment(
    tx: &Transaction<'_>,
    message_id: MessageId,
    attachment_index: u32,
    token: &str,
    attachment_id: AttachmentId,
) -> Result<bool, Error> {
    let changed = tx.execute(
        "UPDATE rcs_media_receive_local SET prepared_attachment_id=?,admission_bytes=0,admission_token=NULL WHERE message_id=? AND attachment_index=? AND admission_token=? AND prepared_attachment_id IS NULL",
        params![attachment_id.to_string(), message_id.to_string(), i64::from(attachment_index), token],
    )? == 1;
    if changed {
        delete_receive_successor(tx, message_id, attachment_index)?;
    }
    Ok(changed)
}

pub(crate) fn finalize_prepared_receive_attachment(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<(), Error> {
    let attachment_id: String = tx.query_row(
        "SELECT prepared_attachment_id FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=? AND prepared_attachment_id IS NOT NULL",
        params![message_id.to_string(), i64::from(attachment_index)],
        |row| row.get(0),
    )?;
    let attachment_id: AttachmentId = attachment_id.parse().map_err(|_| Error::Database)?;
    let descriptor = descriptor_for_attachment(tx, attachment_id)?.ok_or(Error::InvalidRequest(
        "RCS receive attachment is not hosted",
    ))?;
    let message = load_message(tx, message_id)?.ok_or(Error::NotFound)?;
    if apply_receive_state(
        tx,
        message,
        attachment_index,
        RcsMediaSyncState::Stored,
        Some(&descriptor),
        receive_metadata(tx, message_id, attachment_index)?.as_ref(),
    )?
    .is_some()
    {
        return Err(Error::Conflict);
    }
    delete_receive_successor(tx, message_id, attachment_index)?;
    enqueue_state_checkpoint(tx, ctx, message_id, attachment_index)
}

pub(crate) fn mark_receive_state(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    device_id: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
) -> Result<bool, Error> {
    if !matches!(
        state,
        RcsMediaSyncState::Downloading
            | RcsMediaSyncState::Failed
            | RcsMediaSyncState::TooLarge
            | RcsMediaSyncState::QuotaFull
            | RcsMediaSyncState::Expired
    ) {
        return Err(Error::InvalidRequest("RCS receive state"));
    }
    let source: String = tx.query_row(
        "SELECT source_gateway_id FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=?",
        params![message_id.to_string(), i64::from(attachment_index)],
        |row| row.get(0),
    )?;
    if source != device_id.to_string() {
        return Err(Error::InvalidRequest("RCS receive download is not allowed"));
    }
    let current: String = tx.query_row(
        "SELECT state FROM rcs_media_receive WHERE message_id=? AND attachment_index=?",
        params![message_id.to_string(), i64::from(attachment_index)],
        |row| row.get(0),
    )?;
    let swapped = if state == RcsMediaSyncState::TooLarge {
        delete_receive_successor(tx, message_id, attachment_index)?;
        false
    } else {
        swap_receive_successor(tx, message_id, attachment_index)?
    };
    if swapped
        && matches!(
            state,
            RcsMediaSyncState::QuotaFull | RcsMediaSyncState::Downloading
        )
    {
        tx.execute(
            "INSERT OR IGNORE INTO rcs_media_retry_demand(message_id,attachment_index,source_gateway_id) SELECT message_id,attachment_index,source_gateway_id FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=?",
            params![message_id.to_string(), i64::from(attachment_index)],
        )?;
    }
    tx.execute(
        "UPDATE rcs_media_receive_local SET admission_bytes=0,admission_token=NULL WHERE message_id=? AND attachment_index=?",
        params![message_id.to_string(), i64::from(attachment_index)],
    )?;
    let target = if swapped
        && matches!(
            state,
            RcsMediaSyncState::Failed | RcsMediaSyncState::Expired
        ) {
        RcsMediaSyncState::Downloading
    } else {
        state
    };
    if current == "stored" || current == target.code() {
        return Ok(false);
    }
    tx.execute(
        "UPDATE rcs_media_receive SET state=? WHERE message_id=? AND attachment_index=?",
        params![
            target.code(),
            message_id.to_string(),
            i64::from(attachment_index)
        ],
    )?;
    enqueue_state_checkpoint(tx, ctx, message_id, attachment_index)?;
    Ok(true)
}

/// Every compactable event repeats the canonical projection, including any hosted descriptor.
/// A stale callback must never supersede terminal evidence with its obsolete input state.
pub(crate) fn enqueue_state_checkpoint(
    conn: &Connection,
    ctx: &Ctx<'_>,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<(), Error> {
    let message = load_message(conn, message_id)?.ok_or(Error::NotFound)?;
    let (state, reason, attachment, metadata) = if message.direction == Direction::Incoming
        || message.rcs_capture
    {
        if receive_state_authority(conn, ctx.device_id, message_id)? != StateAuthority::Allowed {
            return Err(Error::InvalidRequest("RCS media checkpoint source"));
        }
        let view = receive_view(conn, message_id, attachment_index)?.ok_or(Error::NotFound)?;
        let attachment = if view.state == RcsMediaSyncState::Stored {
            Some(
                descriptor_for_attachment(conn, view.attachment_id.ok_or(Error::Database)?)?
                    .ok_or(Error::Database)?,
            )
        } else {
            None
        };
        (
            view.state,
            None,
            attachment,
            Some(RcsMediaSlotMetadata {
                media_type: view.media_type,
                display_name: view.display_name,
                plaintext_bytes: view.plaintext_bytes,
            }),
        )
    } else {
        if !outgoing_status_authorized(conn, ctx.device_id, message_id, attachment_index)? {
            return Err(Error::InvalidRequest("RCS media checkpoint gateway"));
        }
        let (state, reason): (String, Option<String>) = conn.query_row(
            "SELECT state,reason FROM rcs_media_send_status WHERE message_id=? AND attachment_index=?",
            params![message_id.to_string(), i64::from(attachment_index)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        (
            RcsMediaSyncState::from_code(&state).ok_or(Error::Database)?,
            reason
                .map(|value| RcsMediaNotSentReason::from_code(&value).ok_or(Error::Database))
                .transpose()?,
            None,
            None,
        )
    };
    enqueue(
        conn,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::RcsMediaState {
            message_id,
            attachment_index,
            state,
            reason,
            attachment,
            metadata,
        },
    )?;
    Ok(())
}

impl std::fmt::Debug for PendingReceiveTask {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingReceiveTask")
            .field("message_id", &self.message_id)
            .field("attachment_index", &self.attachment_index)
            .field("source_gateway_id", &self.source_gateway_id)
            .field("media_ref", &"[redacted]")
            .field("media_type", &self.media_type)
            .field("display_name", &self.display_name)
            .field("plaintext_bytes", &self.plaintext_bytes)
            .field("state", &self.state)
            .finish()
    }
}

pub(crate) fn pending_receive_tasks(
    conn: &Connection,
    device_id: DeviceId,
) -> Result<Vec<PendingReceiveTask>, Error> {
    let mut statement = conn.prepare(
        "SELECT l.message_id,l.attachment_index,l.source_gateway_id,l.media_ref,l.media_type,l.display_name,l.plaintext_bytes,r.state FROM rcs_media_receive_local l JOIN rcs_media_receive r USING(message_id,attachment_index) WHERE l.source_gateway_id=? AND (r.state = 'downloading' OR (r.state IN ('failed','quota_full') AND (l.prepared_attachment_id IS NOT NULL OR l.admission_token IS NOT NULL OR EXISTS (SELECT 1 FROM rcs_media_retry_demand d WHERE d.message_id=l.message_id AND d.attachment_index=l.attachment_index AND d.source_gateway_id=l.source_gateway_id)))) ORDER BY l.rowid DESC",
    )?;
    statement
        .query_map([device_id.to_string()], |row| {
            let state: String = row.get(7)?;
            let state = match state.as_str() {
                "downloading" => RcsMediaSyncState::Downloading,
                "failed" => RcsMediaSyncState::Failed,
                "quota_full" => RcsMediaSyncState::QuotaFull,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            Ok(PendingReceiveTask {
                message_id: row
                    .get::<_, String>(0)?
                    .parse()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                attachment_index: u32::try_from(row.get::<_, i64>(1)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                source_gateway_id: row
                    .get::<_, String>(2)?
                    .parse()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                media_ref: String::from_utf8(row.get(3)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                media_type: row.get(4)?,
                display_name: row.get(5)?,
                plaintext_bytes: u64::try_from(row.get::<_, i64>(6)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                state,
            })
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

/// Applies a sanitized per-attachment state. Incoming states update the receive projection and,
/// for `stored`, attach the hosted descriptor to the message exactly like MMS media. Outgoing
/// states update the send-status projection.
#[derive(Clone, Copy)]
pub(crate) struct StateContent<'a> {
    pub(crate) attachment: Option<&'a MediaDescriptor>,
    pub(crate) metadata: Option<&'a RcsMediaSlotMetadata>,
}

type ReceiveProjectionRow = (
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
);

pub(crate) fn apply_state(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    attachment: Option<&MediaDescriptor>,
) -> Result<Option<QuarantineReason>, Error> {
    apply_state_with_metadata(
        conn,
        producer,
        message_id,
        attachment_index,
        state,
        reason,
        StateContent {
            attachment,
            metadata: None,
        },
    )
}

pub(crate) const PENDING_RCS_MEDIA_STATE_BUDGET: i64 = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateAuthority {
    Unavailable,
    Allowed,
    Denied,
}

#[derive(Clone, Copy)]
enum StateLane {
    Nonterminal,
    Stored,
    Terminal,
}

fn state_lane(state: RcsMediaSyncState) -> StateLane {
    if state == RcsMediaSyncState::Stored {
        StateLane::Stored
    } else if !state.is_incoming() && state != RcsMediaSyncState::Sending {
        StateLane::Terminal
    } else {
        StateLane::Nonterminal
    }
}

fn validate_state_content(
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    content: StateContent<'_>,
) -> bool {
    let attachment_shape_ok = match (state, content.attachment) {
        (RcsMediaSyncState::Stored, Some(descriptor)) => descriptor.is_valid(),
        (RcsMediaSyncState::Stored, None) => false,
        (_, Some(_)) => false,
        (_, None) => true,
    };
    (attachment_index as usize) < MAX_RCS_MEDIA_ATTACHMENTS
        && attachment_shape_ok
        && (state == RcsMediaSyncState::NotSent) == reason.is_some()
        && (!state.is_incoming() || content.metadata.is_none_or(RcsMediaSlotMetadata::is_valid))
}

pub(crate) fn is_authorized_receive_target(
    conn: &Connection,
    device_id: DeviceId,
    message_id: MessageId,
) -> Result<bool, Error> {
    Ok(receive_state_authority(conn, device_id, message_id)? == StateAuthority::Allowed)
}

fn receive_state_authority(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
) -> Result<StateAuthority, Error> {
    let Some(message) = load_message(conn, message_id)? else {
        return Ok(StateAuthority::Unavailable);
    };
    let gateway: Option<String> = conn
        .query_row(
            "SELECT gateway_device_id FROM commands WHERE message_id=?",
            [message_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match message.direction {
        Direction::Incoming
            if message.transport == Transport::Rcs && message.source_device_id == producer =>
        {
            StateAuthority::Allowed
        }
        Direction::Outgoing
            if message.transport == Transport::Rcs
                && message.rcs_capture
                && message.source_device_id == producer
                && gateway.is_none() =>
        {
            StateAuthority::Allowed
        }
        _ => StateAuthority::Denied,
    })
}

fn state_authority(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
    state: RcsMediaSyncState,
) -> Result<StateAuthority, Error> {
    if state.is_incoming() {
        return receive_state_authority(conn, producer, message_id);
    }
    let Some(_) = load_message(conn, message_id)? else {
        return Ok(StateAuthority::Unavailable);
    };
    let gateway: Option<String> = conn
        .query_row(
            "SELECT gateway_device_id FROM commands WHERE message_id=?",
            [message_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match gateway {
        None => StateAuthority::Unavailable,
        Some(gateway) if gateway == producer.to_string() => StateAuthority::Allowed,
        Some(_) => StateAuthority::Denied,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_authenticated_state(
    conn: &Connection,
    producer: DeviceId,
    producer_sequence: u64,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    content: StateContent<'_>,
) -> Result<Option<QuarantineReason>, Error> {
    if !validate_state_content(attachment_index, state, reason, content) {
        return Ok(Some(QuarantineReason::InvalidPayload));
    }
    match state_authority(conn, producer, message_id, state)? {
        StateAuthority::Unavailable => stage_state(
            conn,
            producer,
            producer_sequence,
            message_id,
            attachment_index,
            state,
            reason,
            content,
        ),
        StateAuthority::Denied => Ok(Some(QuarantineReason::InvalidPayload)),
        StateAuthority::Allowed => apply_ordered_state(
            conn,
            producer,
            producer_sequence,
            message_id,
            attachment_index,
            state,
            reason,
            content,
        ),
    }
}

pub(crate) fn apply_state_with_metadata(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    content: StateContent<'_>,
) -> Result<Option<QuarantineReason>, Error> {
    if !validate_state_content(attachment_index, state, reason, content) {
        return Ok(Some(QuarantineReason::InvalidPayload));
    }
    apply_authorized_state(
        conn,
        producer,
        message_id,
        attachment_index,
        state,
        reason,
        content,
    )
}

#[allow(clippy::too_many_arguments)]
fn stage_state(
    conn: &Connection,
    producer: DeviceId,
    producer_sequence: u64,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    content: StateContent<'_>,
) -> Result<Option<QuarantineReason>, Error> {
    let key = params![
        producer.to_string(),
        message_id.to_string(),
        i64::from(attachment_index)
    ];
    let existing: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT metadata,stored_attachment FROM pending_rcs_media_states WHERE producer_device_id=? AND message_id=? AND attachment_index=?",
            key,
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let metadata = content.metadata.map(json).transpose()?;
    let attachment = content.attachment.map(json).transpose()?;
    if let Some((known_metadata, known_attachment)) = &existing {
        if metadata
            .as_ref()
            .is_some_and(|value| known_metadata.as_ref().is_some_and(|known| known != value))
            || attachment.as_ref().is_some_and(|value| {
                known_attachment
                    .as_ref()
                    .is_some_and(|known| known != value)
            })
        {
            return Ok(Some(QuarantineReason::PayloadConflict));
        }
    } else {
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM pending_rcs_media_states", [], |row| {
                row.get(0)
            })?;
        if count >= PENDING_RCS_MEDIA_STATE_BUDGET {
            return Ok(Some(QuarantineReason::InvalidPayload));
        }
        conn.execute(
            "INSERT INTO pending_rcs_media_states(producer_device_id,message_id,attachment_index,metadata) VALUES(?,?,?,?)",
            params![producer.to_string(), message_id.to_string(), i64::from(attachment_index), metadata],
        )?;
        crate::duplicate_suppression::invalidate_for_message(conn, message_id)?;
    }
    if existing.is_some() && metadata.is_some() {
        conn.execute(
            "UPDATE pending_rcs_media_states SET metadata=COALESCE(metadata,?) WHERE producer_device_id=? AND message_id=? AND attachment_index=?",
            params![metadata, producer.to_string(), message_id.to_string(), i64::from(attachment_index)],
        )?;
    }
    let sequence = to_i64(producer_sequence)?;
    let (sequence_column, state_column, reason_column) = match state_lane(state) {
        StateLane::Nonterminal => (
            "nonterminal_sequence",
            "nonterminal_state",
            "nonterminal_reason",
        ),
        StateLane::Stored => ("stored_sequence", "stored_state", "stored_reason"),
        StateLane::Terminal => ("terminal_sequence", "terminal_state", "terminal_reason"),
    };
    let sql = format!(
        "UPDATE pending_rcs_media_states SET {sequence_column}=?,{state_column}=?,{reason_column}=?{} WHERE producer_device_id=? AND message_id=? AND attachment_index=? AND ({sequence_column} IS NULL OR {sequence_column}<?)",
        if matches!(state_lane(state), StateLane::Stored) {
            ",stored_attachment=?"
        } else {
            ""
        }
    );
    let producer = producer.to_string();
    let message = message_id.to_string();
    if matches!(state_lane(state), StateLane::Stored) {
        conn.execute(
            &sql,
            params![
                sequence,
                state.code(),
                reason.map(RcsMediaNotSentReason::code),
                attachment,
                producer,
                message,
                i64::from(attachment_index),
                sequence
            ],
        )?;
    } else {
        conn.execute(
            &sql,
            params![
                sequence,
                state.code(),
                reason.map(RcsMediaNotSentReason::code),
                producer,
                message,
                i64::from(attachment_index),
                sequence
            ],
        )?;
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn apply_ordered_state(
    conn: &Connection,
    producer: DeviceId,
    producer_sequence: u64,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    content: StateContent<'_>,
) -> Result<Option<QuarantineReason>, Error> {
    let lane = state_lane(state);
    let column = match lane {
        StateLane::Nonterminal => "nonterminal_sequence",
        StateLane::Stored => "stored_sequence",
        StateLane::Terminal => "terminal_sequence",
    };
    let known: Option<i64> = conn
        .query_row(
            &format!("SELECT {column} FROM rcs_media_state_clocks WHERE producer_device_id=? AND message_id=? AND attachment_index=?"),
            params![producer.to_string(), message_id.to_string(), i64::from(attachment_index)],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let sequence = to_i64(producer_sequence)?;
    if known.is_some_and(|known| known >= sequence) {
        return Ok(None);
    }
    let result = apply_authorized_state(
        conn,
        producer,
        message_id,
        attachment_index,
        state,
        reason,
        content,
    )?;
    if result.is_none() {
        conn.execute(
            "INSERT OR IGNORE INTO rcs_media_state_clocks(producer_device_id,message_id,attachment_index) VALUES(?,?,?)",
            params![producer.to_string(), message_id.to_string(), i64::from(attachment_index)],
        )?;
        conn.execute(
            &format!("UPDATE rcs_media_state_clocks SET {column}=? WHERE producer_device_id=? AND message_id=? AND attachment_index=?"),
            params![sequence, producer.to_string(), message_id.to_string(), i64::from(attachment_index)],
        )?;
    }
    Ok(result)
}

fn apply_authorized_state(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
    state: RcsMediaSyncState,
    reason: Option<RcsMediaNotSentReason>,
    content: StateContent<'_>,
) -> Result<Option<QuarantineReason>, Error> {
    let Some(message) = load_message(conn, message_id)? else {
        return Ok(Some(QuarantineReason::InvalidPayload));
    };
    if state.is_incoming() {
        if state_authority(conn, producer, message_id, state)? != StateAuthority::Allowed {
            return Ok(Some(QuarantineReason::InvalidPayload));
        }
        return apply_receive_state(
            conn,
            message,
            attachment_index,
            state,
            content.attachment,
            content.metadata,
        );
    }
    if message.direction != Direction::Outgoing
        || !outgoing_status_authorized(conn, producer, message_id, attachment_index)?
    {
        return Ok(Some(QuarantineReason::InvalidPayload));
    }
    let current: Option<String> = conn
        .query_row(
            "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=?",
            params![message_id.to_string(), i64::from(attachment_index)],
            |row| row.get(0),
        )
        .optional()?;
    if current.is_some_and(|current| {
        !(state == RcsMediaSyncState::SendFailed
            && matches!(current.as_str(), "sending" | "sent" | "outcome_unknown"))
            && current != RcsMediaSyncState::Sending.code()
            && !(current == RcsMediaSyncState::OutcomeUnknown.code()
                && state == RcsMediaSyncState::Sent)
            && !(current == RcsMediaSyncState::SendFailed.code()
                && state == RcsMediaSyncState::Sent)
    }) {
        return Ok(None);
    }
    conn.execute(
        "INSERT INTO rcs_media_send_status(message_id,attachment_index,state,reason) VALUES(?,?,?,?) ON CONFLICT(message_id,attachment_index) DO UPDATE SET state=excluded.state,reason=excluded.reason",
        params![message_id.to_string(), i64::from(attachment_index), state.code(), reason.map(RcsMediaNotSentReason::code)],
    )?;
    crate::duplicate_suppression::invalidate_for_message(conn, message_id)?;
    Ok(None)
}

struct StagedStateRow {
    producer: String,
    attachment_index: u32,
    metadata: Option<String>,
    nonterminal_sequence: Option<u64>,
    nonterminal_state: Option<String>,
    nonterminal_reason: Option<String>,
    stored_sequence: Option<u64>,
    stored_attachment: Option<String>,
    terminal_sequence: Option<u64>,
    terminal_state: Option<String>,
    terminal_reason: Option<String>,
}

pub(crate) fn reconcile_staged_states(
    conn: &Connection,
    message_id: MessageId,
) -> Result<(), Error> {
    let mut query = conn.prepare(
        "SELECT producer_device_id,attachment_index,metadata,nonterminal_sequence,nonterminal_state,nonterminal_reason,stored_sequence,stored_attachment,terminal_sequence,terminal_state,terminal_reason FROM pending_rcs_media_states WHERE message_id=? ORDER BY producer_device_id,attachment_index",
    )?;
    let rows = query
        .query_map([message_id.to_string()], |row| {
            Ok(StagedStateRow {
                producer: row.get(0)?,
                attachment_index: row.get(1)?,
                metadata: row.get(2)?,
                nonterminal_sequence: row.get(3)?,
                nonterminal_state: row.get(4)?,
                nonterminal_reason: row.get(5)?,
                stored_sequence: row.get(6)?,
                stored_attachment: row.get(7)?,
                terminal_sequence: row.get(8)?,
                terminal_state: row.get(9)?,
                terminal_reason: row.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(query);
    for row in rows {
        let producer: DeviceId = row.producer.parse().map_err(|_| Error::Database)?;
        conn.execute_batch("SAVEPOINT rcs_media_candidate")?;
        let metadata: Option<RcsMediaSlotMetadata> = row
            .metadata
            .as_deref()
            .map(|value| decode(value.as_bytes()))
            .transpose()?;
        let mut rejected = false;
        let mut unavailable = false;
        let candidates = [
            (
                row.nonterminal_sequence,
                row.nonterminal_state.as_deref(),
                row.nonterminal_reason.as_deref(),
                None,
            ),
            (
                row.stored_sequence,
                Some(RcsMediaSyncState::Stored.code()),
                None,
                row.stored_attachment.as_deref(),
            ),
            (
                row.terminal_sequence,
                row.terminal_state.as_deref(),
                row.terminal_reason.as_deref(),
                None,
            ),
        ];
        for (sequence, state, reason, attachment) in candidates {
            let (Some(sequence), Some(state)) = (sequence, state) else {
                continue;
            };
            let state = RcsMediaSyncState::from_code(state).ok_or(Error::Database)?;
            match state_authority(conn, producer, message_id, state)? {
                StateAuthority::Unavailable => {
                    unavailable = true;
                    break;
                }
                StateAuthority::Denied => {
                    rejected = true;
                    break;
                }
                StateAuthority::Allowed => {}
            }
            let reason = reason
                .map(|value| RcsMediaNotSentReason::from_code(value).ok_or(Error::Database))
                .transpose()?;
            let attachment: Option<MediaDescriptor> = attachment
                .map(|value| decode(value.as_bytes()))
                .transpose()?;
            if apply_ordered_state(
                conn,
                producer,
                sequence,
                message_id,
                row.attachment_index,
                state,
                reason,
                StateContent {
                    attachment: attachment.as_ref(),
                    metadata: metadata.as_ref(),
                },
            )?
            .is_some()
            {
                rejected = true;
                break;
            }
        }
        if rejected || unavailable {
            conn.execute_batch("ROLLBACK TO rcs_media_candidate; RELEASE rcs_media_candidate")?;
        } else {
            conn.execute_batch("RELEASE rcs_media_candidate")?;
        }
        if !unavailable {
            delete_staged_state(conn, producer, message_id, row.attachment_index)?;
        }
    }
    Ok(())
}

fn delete_staged_state(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM pending_rcs_media_states WHERE producer_device_id=? AND message_id=? AND attachment_index=?",
        params![producer.to_string(), message_id.to_string(), i64::from(attachment_index)],
    )?;
    Ok(())
}

/// Outgoing media states are produced by the executing gateway, while the message itself was
/// normally composed by another device. Bind the status to the received command and its durable
/// per-index ledger rather than incorrectly treating the composer as the gateway. This also
/// deliberately accepts group messages whose compose transport remained MMS under D5.
pub(crate) fn outgoing_status_authorized(
    conn: &Connection,
    producer: DeviceId,
    message_id: MessageId,
    attachment_index: u32,
) -> Result<bool, Error> {
    // `commands` is written from the command envelope route both by the composing sender and
    // the addressed receiver. Unlike the gateway-local ledger, it is present on every device.
    let gateway: Option<String> = conn
        .query_row(
            "SELECT gateway_device_id FROM commands WHERE message_id=?",
            [message_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(gateway.as_deref() == Some(&producer.to_string())
        && load_message(conn, message_id)?
            .is_some_and(|message| (attachment_index as usize) < message.record.attachments.len()))
}

fn apply_receive_state(
    conn: &Connection,
    mut message: MessagePayload,
    attachment_index: u32,
    state: RcsMediaSyncState,
    attachment: Option<&MediaDescriptor>,
    metadata: Option<&RcsMediaSlotMetadata>,
) -> Result<Option<QuarantineReason>, Error> {
    use QuarantineReason as Q;
    let message_id = message.record.message_id.to_string();
    let attachment_id = attachment.map(|descriptor| descriptor.attachment_id.to_string());
    let known: Option<ReceiveProjectionRow> = conn
        .query_row(
            "SELECT attachment_id,state,media_type,display_name,plaintext_bytes FROM rcs_media_receive WHERE message_id=? AND attachment_index=?",
            params![message_id, i64::from(attachment_index)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    if known
        .as_ref()
        .is_some_and(|(known_attachment, known_state, ..)| {
            known_attachment.is_some()
                && known_state == RcsMediaSyncState::Stored.code()
                && state != RcsMediaSyncState::Stored
        })
    {
        return Ok(None);
    }
    if let (Some((Some(known), ..)), Some(incoming)) = (&known, &attachment_id)
        && known != incoming
    {
        return Ok(Some(Q::PayloadConflict));
    }
    let metadata = metadata.cloned().or_else(|| {
        known
            .as_ref()
            .and_then(|(_, _, media_type, display_name, plaintext_bytes)| {
                Some(RcsMediaSlotMetadata {
                    media_type: media_type.clone()?,
                    display_name: display_name.clone()?,
                    plaintext_bytes: u64::try_from((*plaintext_bytes)?).ok()?,
                })
            })
    });
    if let Some(existing) = known.as_ref()
        && let Some(metadata) = metadata.as_ref()
        && !(existing.2.is_none() && existing.3.is_none() && existing.4.is_none())
        && (existing.2.as_deref() != Some(metadata.media_type.as_str())
            || existing.3.as_deref() != Some(metadata.display_name.as_str())
            || existing.4 != Some(metadata.plaintext_bytes as i64))
    {
        return Ok(Some(Q::PayloadConflict));
    }
    if let Some(descriptor) = attachment
        && (!store_remote_media(conn, std::slice::from_ref(descriptor))?
            || !attach_reference(
                conn,
                &mut message,
                attachment_index,
                descriptor.attachment_id,
            )?)
    {
        return Ok(Some(Q::PayloadConflict));
    }
    conn.execute(
        "INSERT INTO rcs_media_receive(message_id,attachment_index,attachment_id,state,media_type,display_name,plaintext_bytes) VALUES(?,?,?,?,?,?,?) ON CONFLICT(message_id,attachment_index) DO UPDATE SET state=excluded.state,attachment_id=COALESCE(excluded.attachment_id,rcs_media_receive.attachment_id),media_type=COALESCE(rcs_media_receive.media_type,excluded.media_type),display_name=COALESCE(rcs_media_receive.display_name,excluded.display_name),plaintext_bytes=COALESCE(rcs_media_receive.plaintext_bytes,excluded.plaintext_bytes)",
        params![
            message_id,
            i64::from(attachment_index),
            attachment_id,
            state.code(),
            metadata.as_ref().map(|metadata| metadata.media_type.as_str()),
            metadata.as_ref().map(|metadata| metadata.display_name.as_str()),
            metadata.as_ref().map(|metadata| to_i64(metadata.plaintext_bytes)).transpose()?
        ],
    )?;
    crate::duplicate_suppression::invalidate_for_message(conn, crate::parse(&message_id)?)?;
    Ok(None)
}

/// Binds a hosted reference at its original Google index. Successful later indexes are independent
/// of an earlier failed/oversized index, while the message's public attachment list remains in
/// original-index order with gaps represented only by the receive projection.
fn attach_reference(
    conn: &Connection,
    message: &mut MessagePayload,
    attachment_index: u32,
    attachment_id: AttachmentId,
) -> Result<bool, Error> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT attachment_id FROM message_attachments WHERE message_id=? AND position=?",
            params![
                message.record.message_id.to_string(),
                to_i64(u64::from(attachment_index))?
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        return Ok(existing == attachment_id.to_string());
    }
    let message_id = message.record.message_id.to_string();
    conn.execute(
        "INSERT OR IGNORE INTO message_attachments(message_id,position,attachment_id) VALUES(?,?,?)",
        params![message_id, to_i64(u64::from(attachment_index))?, attachment_id.to_string()],
    )?;
    crate::duplicate_suppression::invalidate_for_message(conn, message.record.message_id)?;
    // `MessageRecord.attachments` cannot represent sparse original indexes. Rebuild its compact
    // display order from the durable original-index bindings rather than requiring index zero to
    // have stored first.
    let mut statement = conn.prepare(
        "SELECT attachment_id FROM message_attachments WHERE message_id=? ORDER BY position",
    )?;
    message.record.attachments = statement
        .query_map([message_id.as_str()], |row| row.get::<_, String>(0))?
        .map(|row| {
            Ok(AttachmentReference {
                attachment_id: row?.parse().map_err(|_| Error::Database)?,
                pending: true,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    conn.execute(
        "UPDATE messages SET payload=? WHERE id=?",
        params![json(&*message)?, message_id],
    )?;
    Ok(true)
}

/// Records a demand addressed to this gateway. Other gateways ignore it, and history never
/// triggers a download.
pub(crate) fn apply_demand(
    conn: &Connection,
    device_id: DeviceId,
    message_id: MessageId,
    source_gateway_id: DeviceId,
    attachment_indexes: &[u32],
    historical: bool,
) -> Result<Option<QuarantineReason>, Error> {
    let bounded = !attachment_indexes.is_empty()
        && attachment_indexes.len() <= MAX_RCS_MEDIA_ATTACHMENTS
        && attachment_indexes.windows(2).all(|pair| pair[0] < pair[1])
        && attachment_indexes
            .iter()
            .all(|index| (*index as usize) < MAX_RCS_MEDIA_ATTACHMENTS);
    if !bounded {
        return Ok(Some(QuarantineReason::InvalidPayload));
    }
    if historical || source_gateway_id != device_id {
        return Ok(None);
    }
    for index in attachment_indexes {
        conn.execute(
            "INSERT OR IGNORE INTO rcs_media_retry_demand(message_id,attachment_index,source_gateway_id) VALUES(?,?,?)",
            params![
                message_id.to_string(),
                i64::from(*index),
                source_gateway_id.to_string()
            ],
        )?;
    }
    Ok(None)
}

/// Persists every incoming placeholder before the host is allowed to download.  The Google
/// reference is deliberately absent: it remains in the Android SQLCipher projection.
pub(crate) fn record_receive_manifest(
    tx: &Transaction<'_>,
    message_id: MessageId,
    source_gateway_id: DeviceId,
    attachments: &[RcsIncomingAttachment],
    _historical: bool,
    ctx: &Ctx<'_>,
) -> Result<(), Error> {
    if attachments.len() > MAX_RCS_MEDIA_ATTACHMENTS
        || attachments.iter().enumerate().any(|(position, item)| {
            item.original_index != position as u32
                || item.media_type.is_empty()
                || item.media_type.len() > 255
                || item.display_name.is_empty()
                || item.display_name.len() > 1024
        })
    {
        return Err(Error::InvalidRequest("RCS receive manifest"));
    }
    let mut statement = tx.prepare(
        "SELECT r.attachment_index, l.source_gateway_id, l.media_ref \
         FROM rcs_media_receive r LEFT JOIN rcs_media_receive_local l USING(message_id, attachment_index) \
         WHERE r.message_id=? ORDER BY r.attachment_index",
    )?;
    let slots = statement
        .query_map([message_id.to_string()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<Vec<u8>>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if slots.iter().any(|(_, gateway, _)| {
        gateway
            .as_ref()
            .is_some_and(|gateway| gateway != &source_gateway_id.to_string())
    }) {
        return Err(Error::Conflict);
    }
    let identities = slots
        .iter()
        .zip(attachments)
        .map(|(slot, item)| {
            (
                slot.2
                    .as_deref()
                    .and_then(|value| serde_json::from_slice::<MediaRefIdentity>(value).ok()),
                serde_json::from_str::<MediaRefIdentity>(&item.media_ref).ok(),
            )
        })
        .collect::<Vec<_>>();
    if !slots.is_empty() {
        if slots.len() != attachments.len() {
            return Ok(());
        }
        for ((item, (index, gateway, media_ref)), (old, new)) in
            attachments.iter().zip(&slots).zip(&identities)
        {
            let Some(old_ref) = media_ref.as_deref() else {
                return Ok(());
            };
            if *index != i64::from(item.original_index) || gateway.is_none() {
                return Ok(());
            }
            if old_ref != item.media_ref.as_bytes()
                && !same_media_locator(old.as_ref(), new.as_ref())
                && !same_media_action(old.as_ref(), new.as_ref())
            {
                return Ok(());
            }
        }
    }
    for (position, item) in attachments.iter().enumerate() {
        let state = if item.too_large {
            RcsMediaSyncState::TooLarge
        } else {
            RcsMediaSyncState::Downloading
        };
        let metadata = RcsMediaSlotMetadata {
            media_type: item.media_type.clone(),
            display_name: item.display_name.clone(),
            plaintext_bytes: item.plaintext_bytes,
        };
        tx.execute(
            "INSERT OR IGNORE INTO rcs_media_receive(message_id,attachment_index,state,media_type,display_name,plaintext_bytes) VALUES(?,?,?,?,?,?)",
            params![message_id.to_string(), i64::from(item.original_index), state.code(), metadata.media_type, metadata.display_name, to_i64(metadata.plaintext_bytes)?],
        )?;
        crate::duplicate_suppression::invalidate_for_message(tx, message_id)?;
        // The task row is gateway-local. A replay with the same descriptor is harmless, and an
        // unfinalized, unheld slot on the same gateway may upgrade its local `media_ref` (for
        // example from preview to full-size) without mutating replicated `rcs_media_receive`
        // metadata. A different source gateway is always refused.
        let changed = tx.execute(
            "INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes) VALUES(?,?,?,?,?,?,?) ON CONFLICT(message_id,attachment_index) DO NOTHING",
            params![message_id.to_string(), i64::from(item.original_index), source_gateway_id.to_string(), item.media_ref.as_bytes(), item.media_type, item.display_name, to_i64(item.plaintext_bytes)?],
        )?;
        if changed == 0 {
            let existing = tx.query_row(
                "SELECT l.source_gateway_id, r.state, l.prepared_attachment_id, l.admission_token, l.media_ref, l.media_type, l.display_name, l.plaintext_bytes \
                 FROM rcs_media_receive_local l \
                 JOIN rcs_media_receive r USING(message_id, attachment_index) \
                 WHERE l.message_id=? AND l.attachment_index=?",
                params![message_id.to_string(), i64::from(item.original_index)],
                |row| {
                    Ok(ExistingReceiveSlot {
                        gateway: row.get(0)?,
                        state: row.get(1)?,
                        prepared_attachment_id: row.get(2)?,
                        admission_token: row.get(3)?,
                        media_ref: row.get(4)?,
                        media_type: row.get(5)?,
                        display_name: row.get(6)?,
                        plaintext_bytes: row.get(7)?,
                    })
                },
            )?;
            if existing.gateway != source_gateway_id.to_string() {
                return Err(Error::Conflict);
            }
            if existing.state == RcsMediaSyncState::Stored.code()
                || existing.prepared_attachment_id.is_some()
            {
                continue;
            }
            let item_bytes = to_i64(item.plaintext_bytes)?;
            if existing.media_ref.as_slice() == item.media_ref.as_bytes()
                && existing.media_type == item.media_type
                && existing.display_name == item.display_name
                && existing.plaintext_bytes == item_bytes
            {
                continue;
            }
            if !item.too_large
                && !item.media_ref.is_empty()
                && existing.media_ref.as_slice() != item.media_ref.as_bytes()
            {
                let fallback;
                let (old, new) = if let Some(pair) = identities.get(position) {
                    (&pair.0, &pair.1)
                } else {
                    fallback = (
                        serde_json::from_slice::<MediaRefIdentity>(&existing.media_ref).ok(),
                        serde_json::from_str::<MediaRefIdentity>(&item.media_ref).ok(),
                    );
                    (&fallback.0, &fallback.1)
                };
                let (Some(existing_ref), Some(incoming_ref)) = (old, new) else {
                    continue;
                };
                if same_media_locator(Some(existing_ref), Some(incoming_ref))
                    || !existing_ref.thumbnail_only
                    || incoming_ref.thumbnail_only
                    || !same_media_action(Some(existing_ref), Some(incoming_ref))
                {
                    continue;
                }
                if existing.admission_token.is_some() {
                    store_receive_successor(tx, message_id, item, existing_ref, incoming_ref)?;
                    continue;
                }
                delete_receive_successor(tx, message_id, item.original_index)?;
                tx.execute(
                    "UPDATE rcs_media_receive_local SET media_ref=?,media_type=?,display_name=?,plaintext_bytes=? WHERE message_id=? AND attachment_index=?",
                    params![
                        item.media_ref.as_bytes(),
                        item.media_type,
                        item.display_name,
                        item_bytes,
                        message_id.to_string(),
                        i64::from(item.original_index)
                    ],
                )?;
                if matches!(existing.state.as_str(), "failed" | "expired") {
                    tx.execute(
                        "UPDATE rcs_media_receive SET state=? WHERE message_id=? AND attachment_index=? AND state IN ('failed','expired')",
                        params![
                            RcsMediaSyncState::Downloading.code(),
                            message_id.to_string(),
                            i64::from(item.original_index)
                        ],
                    )?;
                    enqueue_state_checkpoint(tx, ctx, message_id, item.original_index)?;
                }
            }
            continue;
        }
        enqueue_state_checkpoint(tx, ctx, message_id, item.original_index)?;
    }
    Ok(())
}

struct ExistingReceiveSlot {
    gateway: String,
    state: String,
    prepared_attachment_id: Option<String>,
    admission_token: Option<String>,
    media_ref: Vec<u8>,
    media_type: String,
    display_name: String,
    plaintext_bytes: i64,
}

#[derive(Serialize, Deserialize)]
struct ReceiveSuccessor {
    media_ref: String,
    media_type: String,
    display_name: String,
    plaintext_bytes: u64,
    #[serde(default)]
    staged_media_id: Option<String>,
    #[serde(default)]
    staged_key: Option<String>,
}

fn receive_successor_key(message_id: MessageId, index: u32) -> String {
    format!("rcs-media-receive-successor:{message_id}:{index}")
}

fn delete_receive_successor(
    tx: &Transaction<'_>,
    message_id: MessageId,
    index: u32,
) -> Result<(), Error> {
    tx.execute(
        "DELETE FROM metadata WHERE k=?",
        [receive_successor_key(message_id, index)],
    )?;
    Ok(())
}

fn store_receive_successor(
    tx: &Transaction<'_>,
    message_id: MessageId,
    item: &RcsIncomingAttachment,
    staged: &MediaRefIdentity,
    incoming: &MediaRefIdentity,
) -> Result<(), Error> {
    let key = receive_successor_key(message_id, item.original_index);
    if let Some(value) = get_meta(tx, &key)? {
        let previous: ReceiveSuccessor =
            serde_json::from_str(&value).map_err(|_| Error::Database)?;
        let old = serde_json::from_str::<MediaRefIdentity>(&previous.media_ref).ok();
        if same_media_locator(old.as_ref(), Some(incoming))
            || !same_media_action(old.as_ref(), Some(incoming))
        {
            return Ok(());
        }
    }
    let successor = ReceiveSuccessor {
        media_ref: item.media_ref.clone(),
        media_type: item.media_type.clone(),
        display_name: item.display_name.clone(),
        plaintext_bytes: item.plaintext_bytes,
        staged_media_id: staged.media_id.clone(),
        staged_key: staged.key.clone(),
    };
    set_meta(tx, &key, &json(&successor)?)
}

fn swap_receive_successor(
    tx: &Transaction<'_>,
    message_id: MessageId,
    index: u32,
) -> Result<bool, Error> {
    let Some(value) = get_meta(tx, &receive_successor_key(message_id, index))? else {
        return Ok(false);
    };
    let successor: ReceiveSuccessor = serde_json::from_str(&value).map_err(|_| Error::Database)?;
    let current: (String, Option<String>, Vec<u8>) = tx.query_row(
        "SELECT r.state,l.prepared_attachment_id,l.media_ref FROM rcs_media_receive r JOIN rcs_media_receive_local l USING(message_id,attachment_index) WHERE r.message_id=? AND r.attachment_index=?",
        params![message_id.to_string(), i64::from(index)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    delete_receive_successor(tx, message_id, index)?;
    if current.0 == "stored" || current.1.is_some() {
        return Ok(false);
    }
    let current_ref = serde_json::from_slice::<MediaRefIdentity>(&current.2).ok();
    let staged_ref = MediaRefIdentity {
        media_id: successor.staged_media_id,
        key: successor.staged_key,
        thumbnail_only: true,
        action_message_id: None,
    };
    if !same_media_locator(Some(&staged_ref), current_ref.as_ref()) {
        return Ok(false);
    }
    tx.execute(
        "UPDATE rcs_media_receive_local SET media_ref=?,media_type=?,display_name=?,plaintext_bytes=?,admission_bytes=0,admission_token=NULL WHERE message_id=? AND attachment_index=?",
        params![successor.media_ref.as_bytes(), successor.media_type, successor.display_name, to_i64(successor.plaintext_bytes)?, message_id.to_string(), i64::from(index)],
    )?;
    Ok(true)
}

pub(crate) fn recover_receive_successors(tx: &Transaction<'_>, ctx: &Ctx<'_>) -> Result<(), Error> {
    let slots = tx.prepare(
        "SELECT l.message_id,l.attachment_index FROM rcs_media_receive_local l JOIN rcs_media_receive r USING(message_id,attachment_index) JOIN metadata m ON m.k='rcs-media-receive-successor:' || l.message_id || ':' || l.attachment_index WHERE l.prepared_attachment_id IS NULL AND r.state!='stored'"
    )?.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (message_id, index) in slots {
        let message_id = parse(&message_id)?;
        if swap_receive_successor(tx, message_id, index)? {
            let changed = tx.execute(
                "UPDATE rcs_media_receive SET state='downloading' WHERE message_id=? AND attachment_index=? AND state!='downloading'",
                params![message_id.to_string(), i64::from(index)],
            )?;
            if changed != 0 {
                enqueue_state_checkpoint(tx, ctx, message_id, index)?;
            }
        }
    }
    Ok(())
}

fn same_media_action(old: Option<&MediaRefIdentity>, new: Option<&MediaRefIdentity>) -> bool {
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    matches!(
        (old.action_message_id.as_deref(), new.action_message_id.as_deref()),
        (Some(old), Some(new)) if !old.is_empty() && old == new
    )
}

fn same_media_locator(old: Option<&MediaRefIdentity>, new: Option<&MediaRefIdentity>) -> bool {
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    matches!(
        (old.media_id.as_deref(), old.key.as_deref(), new.media_id.as_deref(), new.key.as_deref()),
        (Some(a), Some(b), Some(c), Some(d)) if !a.is_empty() && !b.is_empty() && a == c && b == d
    )
}

#[derive(Deserialize)]
struct MediaRefIdentity {
    #[serde(default)]
    media_id: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    thumbnail_only: bool,
    #[serde(default)]
    action_message_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS commands(command_id TEXT PRIMARY KEY, message_id TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute_batch(RCS_MEDIA_MIGRATION_54).unwrap();
        initialize_caption_ledger(&conn).unwrap();
        conn
    }

    fn command_with(conn: &mut Connection, count: usize) -> (CommandId, Vec<AttachmentId>) {
        let command = CommandId::new();
        let attachments: Vec<AttachmentId> = (0..count).map(|_| AttachmentId::new()).collect();
        let plan = plan_expansion("caption", &attachments).unwrap();
        let tx = conn.transaction().unwrap();
        assert!(materialize(&tx, command, &plan).unwrap());
        tx.commit().unwrap();
        (command, attachments)
    }

    fn state_of(conn: &Connection, command: CommandId, index: u32) -> String {
        conn.query_row(
            "SELECT state FROM rcs_media_send_ledger WHERE command_id=? AND attachment_index=?",
            params![command.to_string(), i64::from(index)],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn ref_exists(conn: &Connection, command: CommandId, index: u32) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM rcs_google_media_refs WHERE command_id=? AND attachment_index=?)",
            params![command.to_string(), i64::from(index)],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// Runs one closure inside a transaction and commits it, so each step is atomic.
    fn step<T>(
        conn: &mut Connection,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let tx = conn.transaction().unwrap();
        let value = f(&tx)?;
        tx.commit().unwrap();
        Ok(value)
    }

    fn drive_to_reference_ready(conn: &mut Connection, command: CommandId, index: u32, at: i64) {
        step(conn, |tx| mark_uploading(tx, command, index)).unwrap();
        step(conn, |tx| {
            mark_reference_ready(tx, command, index, "{\"media_id\":\"m\"}", at)
        })
        .unwrap();
    }

    #[test]
    fn issue_media_decodes_the_strict_go_base64_reference() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        let key = STANDARD.encode([7_u8; 32]);
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        step(&mut conn, |tx| {
            mark_reference_ready(
                tx,
                command,
                0,
                &format!(r#"{{"media_id":"go-media","key":"{key}","mime":"image/jpeg","size":42,"name":"photo.jpg"}}"#),
                1,
            )
        })
        .unwrap();
        let media = step(&mut conn, |tx| issue_media(tx, command, 0, 2)).unwrap();
        assert_eq!(media.key, vec![7; 32]);
        assert_eq!(media.media_id, "go-media");
    }

    #[test]
    fn expansion_gives_each_index_a_tmp_id() {
        let attachments = [
            AttachmentId::new(),
            AttachmentId::new(),
            AttachmentId::new(),
        ];
        let plan = plan_expansion("caption", &attachments).unwrap();
        assert_eq!(
            plan.iter().map(|p| p.attachment_index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        let tmp_ids: std::collections::BTreeSet<_> = plan.iter().map(|p| &p.tmp_id).collect();
        assert_eq!(tmp_ids.len(), 3);
    }

    #[test]
    fn expansion_allows_media_only_and_refuses_empty_oversized_and_long_text() {
        let one = [AttachmentId::new()];
        assert!(plan_expansion("", &one).is_ok());
        assert!(plan_expansion("x", &[]).is_err());
        let too_many: Vec<_> = (0..=MAX_RCS_MEDIA_ATTACHMENTS)
            .map(|_| AttachmentId::new())
            .collect();
        assert!(plan_expansion("x", &too_many).is_err());
        let long = "x".repeat(MAX_RCS_TEXT_BYTES + 1);
        assert!(plan_expansion(&long, &one).is_err());
    }

    #[test]
    fn materialize_is_idempotent_for_the_same_plan_and_refuses_a_changed_one() {
        let mut conn = ledger();
        let command = CommandId::new();
        let attachments = [AttachmentId::new(), AttachmentId::new()];
        let plan = plan_expansion("hi", &attachments).unwrap();
        {
            let tx = conn.transaction().unwrap();
            assert!(materialize(&tx, command, &plan).unwrap());
            tx.commit().unwrap();
        }
        {
            let tx = conn.transaction().unwrap();
            assert!(!materialize(&tx, command, &plan).unwrap());
            let other = plan_expansion("hi", &[AttachmentId::new(), AttachmentId::new()]).unwrap();
            assert_eq!(
                materialize(&tx, command, &other),
                Err(Error::InvalidRequest("RCS media plan changed"))
            );
        }
        let rows = ledger_rows(&conn, command).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.state == LedgerState::Pending));
    }

    #[test]
    fn tmp_id_dedup_maps_each_google_id_back_to_its_command_and_index() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        let rows = ledger_rows(&conn, command).unwrap();
        for row in &rows {
            let tmp = row.tmp_id.as_deref().unwrap();
            assert_eq!(
                attachment_for_tmp_id(&conn, tmp).unwrap(),
                Some((command, row.attachment_index))
            );
        }
        assert_eq!(attachment_for_tmp_id(&conn, "unknown").unwrap(), None);
    }

    #[test]
    fn echo_slot_requires_tmp_id_to_match_current_ledger_row() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        let mut store = client.lock().unwrap();
        let conn = &mut store.conn;
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        let tx = conn.transaction().unwrap();
        let plan = plan_expansion("", &[attachment]).unwrap();
        materialize(&tx, command, &plan).unwrap();
        tx.execute(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
        bind_echo_target(&tx, command, 0, "google-conversation").unwrap();
        let tmp_id = &plan[0].tmp_id;
        assert_eq!(
            echo_slot(
                &tx,
                device,
                message.record.conversation_id,
                "google-conversation",
                tmp_id
            )
            .unwrap(),
            Some((command, 0, message.record.message_id))
        );
        tx.execute(
            "UPDATE rcs_media_send_ledger SET tmp_id='different' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
        assert_eq!(
            echo_slot(
                &tx,
                device,
                message.record.conversation_id,
                "google-conversation",
                tmp_id
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn expiry_is_guarded_bounded_and_resumes_after_reopen() {
        let (_dir, client, device) = client();
        let config = client.lock().unwrap().config.clone();
        let profile = KeyProfile::new(config.vault_id.0, 1).unwrap();
        let passphrase = "correct horse battery staple";
        let root = derive_root_key(passphrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        {
            let mut store = client.lock().unwrap();
            let tx = store.conn.transaction().unwrap();
            for sequence in 1..=101 {
                let mut message = rcs_message(device, Direction::Outgoing);
                message.record.source_sequence = SourceSequence(sequence);
                message.provider_message_id = None;
                let attachment = AttachmentId::new();
                message.record.attachments.push(AttachmentReference {
                    attachment_id: attachment,
                    pending: true,
                });
                let command = CommandId::new();
                insert_message(&tx, &message).unwrap();
                record_command(&tx, command, message.record.message_id, device).unwrap();
                materialize(&tx, command, &plan_expansion("", &[attachment]).unwrap()).unwrap();
                tx.execute("UPDATE rcs_media_send_ledger SET state='accepted',permit_at_ms=1000 WHERE command_id=?", [command.to_string()]).unwrap();
                tx.execute("INSERT INTO rcs_media_send_status(message_id,attachment_index,state) VALUES(?,0,'sending')", [message.record.message_id.to_string()]).unwrap();
                set_meta(&tx, &confirmation_key(command, 0), "1000").unwrap();
            }
            tx.commit().unwrap();
        }
        assert_eq!(
            client.expire_rcs_media_confirmations_at(121_000).unwrap(),
            0
        );
        client.unlock(&profile, &header, passphrase).unwrap();
        {
            let store = client.lock().unwrap();
            set_meta(&store.conn, "restore_guard", "1").unwrap();
        }
        assert_eq!(
            client.expire_rcs_media_confirmations_at(121_000).unwrap(),
            0
        );
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute("DELETE FROM metadata WHERE k='restore_guard'", [])
                .unwrap();
        }
        let sentinel = {
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            let message: String = conn
                .query_row("SELECT id FROM messages LIMIT 1", [], |row| row.get(0))
                .unwrap();
            enqueue_without_sealing(
                conn,
                &ctx,
                EnvelopePurpose::Event,
                None,
                None,
                &PrivatePayload::RcsMediaState {
                    message_id: parse(&message).unwrap(),
                    attachment_index: 0,
                    state: RcsMediaSyncState::Sending,
                    reason: None,
                    attachment: None,
                    metadata: None,
                },
            )
            .unwrap()
            .0
        };
        assert_eq!(
            client.expire_rcs_media_confirmations_at(121_000).unwrap(),
            100
        );
        {
            let store = client.lock().unwrap();
            let pending: i64 = store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM metadata WHERE k GLOB 'rcs-media-confirm:*'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let unsealed: i64 = store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM outbox WHERE state='unsealed'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(pending, 1);
            assert!(unsealed >= 101);
            let sentinel_state: String = store
                .conn
                .query_row(
                    "SELECT state FROM outbox WHERE envelope_id=?",
                    [sentinel.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(sentinel_state, "unsealed");
        }
        drop(client);
        let reopened = Client::open(config, DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
        assert_eq!(
            reopened.expire_rcs_media_confirmations_at(121_000).unwrap(),
            0
        );
        reopened.unlock(&profile, &header, passphrase).unwrap();
        assert_eq!(
            reopened.expire_rcs_media_confirmations_at(121_000).unwrap(),
            1
        );
        assert_eq!(
            reopened.expire_rcs_media_confirmations_at(121_000).unwrap(),
            0
        );
        assert!(reopened.seal_pending_batch(MAX_SEAL_BATCH).unwrap() >= 1);
        let store = reopened.lock().unwrap();
        let remaining: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM metadata WHERE k GLOB 'rcs-media-confirm:*'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn happy_path_runs_every_transition_then_accepts_and_drops_the_reference() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        drive_to_reference_ready(&mut conn, command, 0, 1_000);
        assert_eq!(state_of(&conn, command, 0), "reference_ready");
        assert_eq!(
            media_ref(&conn, command, 0).unwrap().as_deref(),
            Some("{\"media_id\":\"m\"}")
        );
        assert_eq!(
            step(&mut conn, |tx| issue_permit(tx, command, 0, 1_500)).unwrap(),
            PermitDecision::Issued
        );
        assert_eq!(state_of(&conn, command, 0), "permit_issued");
        step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
        assert_eq!(state_of(&conn, command, 0), "committed");
        let report = step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")).unwrap();
        assert_eq!(report.sync, RcsMediaSyncState::Sending);
        assert!(!report.publish_current);
        assert_eq!(state_of(&conn, command, 0), "accepted");
        assert!(!ref_exists(&conn, command, 0));
        assert_eq!(next_attachment(&conn, command).unwrap(), None);
    }

    #[test]
    fn late_ok_after_unknown_does_not_open_the_next_slot() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        drive_to_reference_ready(&mut conn, command, 0, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
        step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
        step(&mut conn, |tx| record_outcome(tx, command, 0, "failed")).unwrap();
        let report = step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")).unwrap();
        assert!(!report.publish_current);
        assert_eq!(state_of(&conn, command, 0), "outcome_unknown");
        assert_eq!(state_of(&conn, command, 1), "pending");
    }

    #[test]
    fn upload_must_start_from_pending_and_only_the_lowest_open_index_moves() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        assert_eq!(
            step(&mut conn, |tx| mark_uploading(tx, command, 1)),
            Err(Error::InvalidRequest("RCS media attachment order"))
        );
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        assert_eq!(
            step(&mut conn, |tx| mark_uploading(tx, command, 0)),
            Err(Error::InvalidRequest("RCS media state"))
        );
    }

    #[test]
    fn reference_must_be_stored_by_an_upload_and_be_bounded() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        assert_eq!(
            step(&mut conn, |tx| mark_reference_ready(
                tx, command, 0, "{}", 1
            )),
            Err(Error::InvalidRequest("RCS media state"))
        );
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        assert_eq!(
            step(&mut conn, |tx| mark_reference_ready(tx, command, 0, "", 1)),
            Err(Error::InvalidRequest("RCS media reference"))
        );
        let huge = "x".repeat(MAX_MEDIA_REF_BYTES + 1);
        assert_eq!(
            step(&mut conn, |tx| mark_reference_ready(
                tx, command, 0, &huge, 1
            )),
            Err(Error::InvalidRequest("RCS media reference"))
        );
    }

    #[test]
    fn permit_refuses_a_stale_or_future_reference_and_returns_it_to_pending() {
        for now in [
            1_000 + REFERENCE_MAX_AGE_MS,
            1_000 + REFERENCE_MAX_AGE_MS + 5,
            999,
        ] {
            let mut conn = ledger();
            let (command, _) = command_with(&mut conn, 1);
            drive_to_reference_ready(&mut conn, command, 0, 1_000);
            assert_eq!(
                step(&mut conn, |tx| issue_permit(tx, command, 0, now)).unwrap(),
                PermitDecision::ReuploadRequired,
                "now={now}"
            );
            assert_eq!(state_of(&conn, command, 0), "pending");
            assert!(!ref_exists(&conn, command, 0));
        }
    }

    #[test]
    fn a_reference_just_under_an_hour_still_permits() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        drive_to_reference_ready(&mut conn, command, 0, 1_000);
        assert_eq!(
            step(&mut conn, |tx| issue_permit(
                tx,
                command,
                0,
                1_000 + REFERENCE_MAX_AGE_MS - 1
            ))
            .unwrap(),
            PermitDecision::Issued
        );
    }

    #[test]
    fn permit_and_commit_follow_their_predecessor_states_only() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        assert_eq!(
            step(&mut conn, |tx| issue_permit(tx, command, 0, 1)),
            Err(Error::InvalidRequest("RCS media state"))
        );
        assert_eq!(
            step(&mut conn, |tx| record_commit(tx, command, 0)),
            Err(Error::InvalidRequest("RCS media state"))
        );
        drive_to_reference_ready(&mut conn, command, 0, 1);
        assert_eq!(
            step(&mut conn, |tx| record_commit(tx, command, 0)),
            Err(Error::InvalidRequest("RCS media state"))
        );
    }

    #[test]
    fn committed_non_success_is_terminal_outcome_unknown() {
        for code in [
            "rejected",
            "failed",
            "unknown",
            "outcome_unknown",
            "too_large",
        ] {
            let mut conn = ledger();
            let (command, _) = command_with(&mut conn, 2);
            drive_to_reference_ready(&mut conn, command, 0, 1);
            step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
            step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
            let report = step(&mut conn, |tx| record_outcome(tx, command, 0, code)).unwrap();
            assert_eq!(report.sync, RcsMediaSyncState::OutcomeUnknown, "{code}");
            assert_eq!(state_of(&conn, command, 0), "outcome_unknown", "{code}");
            assert_eq!(
                next_attachment(&conn, command)
                    .unwrap()
                    .unwrap()
                    .attachment_index,
                1,
                "a later attachment still proceeds after {code}"
            );
        }
    }

    #[test]
    fn permit_without_commit_refuses_known_codes_and_is_unknown_otherwise() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        drive_to_reference_ready(&mut conn, command, 0, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
        let report = step(&mut conn, |tx| {
            record_outcome(tx, command, 0, "not_allowed_mime")
        })
        .unwrap();
        assert_eq!(report.sync, RcsMediaSyncState::NotSent);
        assert_eq!(report.reason, Some(RcsMediaNotSentReason::NotAllowedMime));
        assert_eq!(state_of(&conn, command, 0), "refused");
        assert_eq!(
            next_attachment(&conn, command)
                .unwrap()
                .unwrap()
                .attachment_index,
            1
        );

        drive_to_reference_ready(&mut conn, command, 1, 3);
        step(&mut conn, |tx| issue_permit(tx, command, 1, 4)).unwrap();
        let report = step(&mut conn, |tx| record_outcome(tx, command, 1, "failed")).unwrap();
        assert_eq!(report.sync, RcsMediaSyncState::OutcomeUnknown);
        assert_eq!(state_of(&conn, command, 1), "outcome_unknown");
    }

    #[test]
    fn permit_stage_refusal_codes_map_to_their_reasons() {
        for (code, reason) in [
            ("too_large", RcsMediaNotSentReason::TooLarge),
            ("rejected", RcsMediaNotSentReason::Rejected),
        ] {
            let mut conn = ledger();
            let (command, _) = command_with(&mut conn, 1);
            drive_to_reference_ready(&mut conn, command, 0, 1);
            step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
            let report = step(&mut conn, |tx| record_outcome(tx, command, 0, code)).unwrap();
            assert_eq!(report.reason, Some(reason));
        }
    }

    #[test]
    fn upload_stage_transient_codes_return_to_pending_and_refusals_are_terminal() {
        for code in ["failed", "busy", "expired", "unknown"] {
            let mut conn = ledger();
            let (command, _) = command_with(&mut conn, 1);
            step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
            let report = step(&mut conn, |tx| record_outcome(tx, command, 0, code)).unwrap();
            assert_eq!(report.sync, RcsMediaSyncState::Sending, "{code}");
            assert_eq!(state_of(&conn, command, 0), "pending", "{code}");
        }
        for code in ["not_allowed_mime", "too_large", "rejected"] {
            let mut conn = ledger();
            let (command, _) = command_with(&mut conn, 1);
            drive_to_reference_ready(&mut conn, command, 0, 1);
            let report = step(&mut conn, |tx| record_outcome(tx, command, 0, code)).unwrap();
            assert_eq!(report.sync, RcsMediaSyncState::NotSent, "{code}");
            assert_eq!(state_of(&conn, command, 0), "refused", "{code}");
            assert!(!ref_exists(&conn, command, 0), "{code}");
        }
    }

    #[test]
    fn members_changed_refuses_the_current_and_all_later_indexes_as_a_unit() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 4);
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        let report = step(&mut conn, |tx| {
            record_outcome(tx, command, 0, "members_changed")
        })
        .unwrap();
        assert_eq!(report.sync, RcsMediaSyncState::MembersChanged);
        assert_eq!(report.refused_indexes, vec![1, 2, 3]);
        for index in 0..4 {
            assert_eq!(state_of(&conn, command, index), "refused", "index {index}");
        }
        assert_eq!(next_attachment(&conn, command).unwrap(), None);
    }

    #[test]
    fn members_changed_after_commit_is_unknown_and_still_refuses_the_rest() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        drive_to_reference_ready(&mut conn, command, 0, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
        step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
        let report = step(&mut conn, |tx| {
            record_outcome(tx, command, 0, "members_changed")
        })
        .unwrap();
        assert_eq!(report.sync, RcsMediaSyncState::OutcomeUnknown);
        assert_eq!(report.refused_indexes, vec![1]);
        assert_eq!(state_of(&conn, command, 1), "refused");
    }

    #[test]
    fn members_changed_never_refuses_an_already_committed_later_slot() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 3);
        drive_to_reference_ready(&mut conn, command, 0, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
        step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
        step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")).unwrap();
        drive_to_reference_ready(&mut conn, command, 1, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 1, 2)).unwrap();
        step(&mut conn, |tx| record_commit(tx, command, 1)).unwrap();

        let (refused_indexes, caption_refused) =
            step(&mut conn, |tx| refuse_remaining_unattempted(tx, command, 0)).unwrap();

        assert_eq!(refused_indexes, vec![2]);
        assert!(!caption_refused);
        assert_eq!(state_of(&conn, command, 1), "committed");
        assert_eq!(state_of(&conn, command, 2), "refused");
    }

    #[test]
    fn outcomes_outside_the_vocabulary_for_their_state_are_rejected() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        drive_to_reference_ready(&mut conn, command, 0, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
        assert_eq!(
            step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")),
            Err(Error::InvalidRequest("RCS media outcome"))
        );
        assert_eq!(
            step(&mut conn, |tx| record_outcome(tx, command, 0, "made_up")),
            Err(Error::InvalidRequest("RCS media outcome"))
        );
        assert_eq!(state_of(&conn, command, 0), "permit_issued");
    }

    #[test]
    fn third_failed_upload_attempt_refuses_the_attachment_as_failed_and_keeps_the_rest() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        for attempt in 1..MAX_PRE_PERMIT_UPLOAD_FAILURES {
            step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
            let report = step(&mut conn, |tx| record_outcome(tx, command, 0, "busy")).unwrap();
            assert_eq!(report.sync, RcsMediaSyncState::Sending, "attempt {attempt}");
            assert_eq!(state_of(&conn, command, 0), "pending", "attempt {attempt}");
        }
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        let report = step(&mut conn, |tx| record_outcome(tx, command, 0, "failed")).unwrap();
        assert_eq!(report.sync, RcsMediaSyncState::NotSent);
        assert_eq!(report.reason, Some(RcsMediaNotSentReason::Failed));
        assert!(report.refused_indexes.is_empty());
        assert_eq!(state_of(&conn, command, 0), "refused");
        assert!(!ref_exists(&conn, command, 0));
        assert_eq!(state_of(&conn, command, 1), "pending");
        step(&mut conn, |tx| mark_uploading(tx, command, 1)).unwrap();
    }

    #[test]
    fn a_retry_after_a_transient_upload_failure_uses_the_same_tmp_id() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 1);
        let before = ledger_rows(&conn, command).unwrap()[0].tmp_id.clone();
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        step(&mut conn, |tx| record_outcome(tx, command, 0, "busy")).unwrap();
        assert_eq!(ledger_rows(&conn, command).unwrap()[0].tmp_id, before);
    }

    #[test]
    fn crash_recovery_retries_uploads_and_marks_permits_and_commits_unknown() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 4);
        // 0 uploading, 1 reference_ready, 2 permit_issued, 3 committed (by hand: crash coverage).
        conn.execute_batch(&format!(
            "UPDATE rcs_media_send_ledger SET state='uploading' WHERE command_id='{c}' AND attachment_index=0;
             UPDATE rcs_media_send_ledger SET state='reference_ready',uploaded_at_ms=1 WHERE command_id='{c}' AND attachment_index=1;
             INSERT INTO rcs_google_media_refs(command_id,attachment_index,media_ref) VALUES('{c}',1,x'7b7d');
             UPDATE rcs_media_send_ledger SET state='permit_issued' WHERE command_id='{c}' AND attachment_index=2;
             UPDATE rcs_media_send_ledger SET state='committed' WHERE command_id='{c}' AND attachment_index=3;",
            c = command
        ))
        .unwrap();
        step(&mut conn, recover_interrupted).unwrap();
        assert_eq!(state_of(&conn, command, 0), "pending");
        assert_eq!(state_of(&conn, command, 1), "pending");
        assert!(!ref_exists(&conn, command, 1));
        assert_eq!(state_of(&conn, command, 2), "outcome_unknown");
        assert_eq!(state_of(&conn, command, 3), "outcome_unknown");
        assert_eq!(
            next_attachment(&conn, command)
                .unwrap()
                .unwrap()
                .attachment_index,
            0
        );
    }

    #[test]
    fn crash_recovery_leaves_terminal_rows_and_their_absence_of_references_alone() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 2);
        drive_to_reference_ready(&mut conn, command, 0, 1);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 2)).unwrap();
        step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
        step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")).unwrap();
        step(&mut conn, recover_interrupted).unwrap();
        assert_eq!(state_of(&conn, command, 0), "accepted");
        assert_eq!(state_of(&conn, command, 1), "pending");
    }

    #[test]
    fn next_attachment_skips_terminal_rows_in_index_order() {
        let mut conn = ledger();
        let (command, _) = command_with(&mut conn, 3);
        step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
        step(&mut conn, |tx| {
            record_outcome(tx, command, 0, "not_allowed_mime")
        })
        .unwrap();
        assert_eq!(
            next_attachment(&conn, command)
                .unwrap()
                .unwrap()
                .attachment_index,
            1
        );
    }

    #[test]
    fn media_ref_and_permit_reject_cross_command_lookups() {
        let mut conn = ledger();
        let (first, _) = command_with(&mut conn, 1);
        let (second, _) = command_with(&mut conn, 1);
        drive_to_reference_ready(&mut conn, first, 0, 1);
        assert!(media_ref(&conn, second, 0).unwrap().is_none());
        assert_eq!(
            step(&mut conn, |tx| issue_permit(tx, second, 0, 2)),
            Err(Error::InvalidRequest("RCS media state"))
        );
    }

    #[test]
    fn demand_is_recorded_only_on_the_addressed_gateway() {
        let conn = ledger();
        let gateway = DeviceId::new();
        let other = DeviceId::new();
        let message = MessageId::new();
        let demanded = [0, 2];
        assert_eq!(
            apply_demand(&conn, other, message, gateway, &demanded, false).unwrap(),
            None
        );
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM rcs_media_retry_demand", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
        assert_eq!(
            apply_demand(&conn, gateway, message, gateway, &demanded, false).unwrap(),
            None
        );
        assert_eq!(
            apply_demand(&conn, gateway, message, gateway, &demanded, false).unwrap(),
            None
        );
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM rcs_media_retry_demand", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn demand_validation_refuses_unsorted_duplicate_and_out_of_range_indexes() {
        let conn = ledger();
        let gateway = DeviceId::new();
        let message = MessageId::new();
        for indexes in [
            vec![],
            vec![2, 1],
            vec![1, 1],
            vec![MAX_RCS_MEDIA_ATTACHMENTS as u32],
        ] {
            assert_eq!(
                apply_demand(&conn, gateway, message, gateway, &indexes, false).unwrap(),
                Some(QuarantineReason::InvalidPayload),
                "{indexes:?}"
            );
        }
    }

    #[test]
    fn demand_from_history_is_ignored() {
        let conn = ledger();
        let gateway = DeviceId::new();
        assert_eq!(
            apply_demand(&conn, gateway, MessageId::new(), gateway, &[0], true).unwrap(),
            None
        );
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM rcs_media_retry_demand", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn payload_kinds_are_known_and_identities_are_latest_per_message_and_index() {
        let message_id = MessageId::new();
        let gateway = DeviceId::new();
        let state = PrivatePayload::RcsMediaState {
            message_id,
            attachment_index: 2,
            state: RcsMediaSyncState::Downloading,
            reason: None,
            attachment: None,
            metadata: None,
        };
        let demand = PrivatePayload::RcsMediaDemand {
            message_id,
            source_gateway_id: gateway,
            attachment_indexes: vec![1, 2],
        };
        assert!(is_known_private_payload_kind("rcs_media_state"));
        assert!(is_known_private_payload_kind("rcs_media_demand"));
        assert_eq!(
            compaction_identity(&state),
            Some(format!("rcs-media-state:{message_id}:2"))
        );
        assert_eq!(
            compaction_identity(&demand),
            Some(format!("rcs-media-demand:{message_id}:{gateway}:1,2"))
        );
    }

    #[test]
    fn sanitized_state_payload_never_names_google_identifiers() {
        let payload = PrivatePayload::RcsMediaState {
            message_id: MessageId::new(),
            attachment_index: 0,
            state: RcsMediaSyncState::NotSent,
            reason: Some(RcsMediaNotSentReason::TooLarge),
            attachment: None,
            metadata: None,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["kind"], "rcs_media_state");
        assert_eq!(value["state"], "not_sent");
        assert_eq!(value["reason"], "too_large");
        assert!(value.get("attachment").is_none());
        let without_reason = PrivatePayload::RcsMediaState {
            message_id: MessageId::new(),
            attachment_index: 0,
            state: RcsMediaSyncState::Sent,
            reason: None,
            attachment: None,
            metadata: None,
        };
        let value = serde_json::to_value(&without_reason).unwrap();
        assert!(value.get("reason").is_none());
    }

    fn client() -> (tempfile::TempDir, Client, DeviceId) {
        let dir = tempfile::TempDir::new().unwrap();
        let device = DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("rcs-media.db"),
                vault_id: VaultId::new(),
                device_id: device,
            },
            DatabaseKey::new(&[11; 32]).unwrap(),
        )
        .unwrap();
        (dir, client, device)
    }

    fn rcs_message(source: DeviceId, direction: Direction) -> MessagePayload {
        MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: ConversationId::new(),
                source_sequence: SourceSequence(1),
                attachments: vec![],
            },
            source_device_id: source,
            provider_message_id: Some("rcs-media-test".into()),
            sender_address: Some("+15555550100".into()),
            recipients: vec![],
            subject: None,
            body: "caption".into(),
            transport: Transport::Rcs,
            direction,
            rcs_capture: false,
            imported: false,
            sent_at_ms: Some(1),
            ordered_at_ms: None,
            mms_context: None,
        }
    }

    fn descriptor(id: AttachmentId) -> MediaDescriptor {
        MediaDescriptor {
            attachment_id: id,
            remote_object_id: uuid::Uuid::new_v4().to_string(),
            media_type: "image/jpeg".into(),
            display_name: "a.jpg".into(),
            plaintext_bytes: 42,
            ciphertext_bytes: 64,
            ciphertext_sha256: "ab".repeat(32),
            stream_version: STREAM_VERSION,
            file_key: [7; 32],
        }
    }

    #[test]
    fn stored_state_attaches_the_hosted_descriptor_like_mms_media() {
        let (_dir, client, _device) = client();
        let gateway = DeviceId::new();
        let message = rcs_message(gateway, Direction::Incoming);
        let message_id = message.record.message_id;
        let store = client.lock().unwrap();
        let conn = &store.conn;
        insert_message(conn, &message).unwrap();
        let id = AttachmentId::new();
        let media = descriptor(id);
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::Stored,
                None,
                Some(&media)
            )
            .unwrap(),
            None
        );
        let row = attachment_row(conn, id).unwrap().unwrap();
        assert_eq!(
            row.remote_object_id.as_deref(),
            Some(media.remote_object_id.as_str())
        );
        let stored = load_message(conn, message_id).unwrap().unwrap();
        assert_eq!(stored.record.attachments.len(), 1);
        assert_eq!(stored.record.attachments[0].attachment_id, id);
        let receive: (String, Option<String>) = conn
            .query_row(
                "SELECT state,attachment_id FROM rcs_media_receive WHERE message_id=? AND attachment_index=0",
                [message_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(receive, ("stored".into(), Some(id.to_string())));
    }

    #[test]
    fn sparse_stored_states_preserve_original_indexes_and_cannot_rebind_an_attachment() {
        let (_dir, client, _device) = client();
        let gateway = DeviceId::new();
        let message = rcs_message(gateway, Direction::Incoming);
        let message_id = message.record.message_id;
        let store = client.lock().unwrap();
        let conn = &store.conn;
        insert_message(conn, &message).unwrap();
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::TooLarge,
                None,
                None,
            )
            .unwrap(),
            None
        );
        let out_of_order = descriptor(AttachmentId::new());
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                1,
                RcsMediaSyncState::Stored,
                None,
                Some(&out_of_order)
            )
            .unwrap(),
            None
        );
        let position: i64 = conn
            .query_row(
                "SELECT position FROM message_attachments WHERE message_id=? AND attachment_id=?",
                params![
                    message_id.to_string(),
                    out_of_order.attachment_id.to_string()
                ],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(position, 1);
        let first = descriptor(AttachmentId::new());
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::Stored,
                None,
                Some(&first)
            )
            .unwrap(),
            None
        );
        let rebind = descriptor(AttachmentId::new());
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::Stored,
                None,
                Some(&rebind)
            )
            .unwrap(),
            Some(QuarantineReason::PayloadConflict)
        );
    }

    #[test]
    fn exhausted_local_receive_budget_defers_without_claiming_hosted_quota_full() {
        let (_dir, client, device) = client();
        let message_id = MessageId::new();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        conn.execute(
            "INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,?,?)",
            params![message_id.to_string(), 0_i64, "downloading"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes) VALUES(?,?,?,?,?,?,?,?)",
            params![
                message_id.to_string(),
                0_i64,
                device.to_string(),
                b"local-only-ref".as_slice(),
                "image/jpeg",
                "a.jpg",
                42_i64,
                to_i64(RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES).unwrap(),
            ],
        )
        .unwrap();

        conn.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,1,'downloading')", [message_id.to_string()]).unwrap();
        conn.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes) VALUES(?,1,?,X'00','image/jpeg','new.jpg',42)",
            params![message_id.to_string(), device.to_string()]).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert_eq!(
            admit_receive_download(
                &tx,
                device,
                message_id,
                1,
                Some(MAX_ATTACHMENT_CIPHERTEXT_BYTES),
            )
            .unwrap(),
            ReceiveDownloadAdmission::CapacityUnavailable,
        );
    }

    #[test]
    fn pending_receive_tasks_include_prepared_retryable_work_for_finalization_after_restart() {
        let (_dir, client, device) = client();
        let message_id = MessageId::new();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        conn.execute(
            "INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,?,?)",
            params![message_id.to_string(), 0_i64, "failed"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,prepared_attachment_id) VALUES(?,?,?,?,?,?,?,?)",
            params![
                message_id.to_string(),
                0_i64,
                device.to_string(),
                b"local-only-ref".as_slice(),
                "image/jpeg",
                "a.jpg",
                42_i64,
                AttachmentId::new().to_string(),
            ],
        )
        .unwrap();

        let tasks = pending_receive_tasks(conn, device).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].message_id, message_id);
        assert_eq!(tasks[0].state, RcsMediaSyncState::Failed);
    }

    #[test]
    fn unprepared_retryable_tasks_require_demand() {
        let (_dir, client, device) = client();
        let message_id = MessageId::new();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        for (index, state) in [(0_i64, "failed"), (1, "quota_full")] {
            conn.execute(
                "INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,?,?)",
                params![message_id.to_string(), index, state],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes) VALUES(?,?,?,?,?,?,?)",
                params![message_id.to_string(), index, device.to_string(), b"ref".as_slice(), "image/jpeg", "a.jpg", 42_i64],
            ).unwrap();
        }
        assert!(pending_receive_tasks(conn, device).unwrap().is_empty());
        apply_demand(conn, device, message_id, device, &[0, 1], false).unwrap();
        assert_eq!(pending_receive_tasks(conn, device).unwrap().len(), 2);
        conn.execute(
            "DELETE FROM rcs_media_retry_demand WHERE message_id=?",
            [message_id.to_string()],
        )
        .unwrap();
        assert!(pending_receive_tasks(conn, device).unwrap().is_empty());
    }

    #[test]
    fn receive_admission_grows_for_actual_bytes_with_room() {
        let (dir, client, device) = client();
        let id = MessageId::new();
        {
            let store = client.lock().unwrap();
            store.conn.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [id.to_string()]).unwrap();
            store.conn.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes,admission_token) VALUES(?,0,?,X'00','invalid','a.jpg',1,72,'token')", params![id.to_string(), device.to_string()]).unwrap();
        }
        let source = dir.path().join("download");
        std::fs::write(&source, vec![1; 100]).unwrap();
        assert!(
            client
                .import_rcs_media_download(id, 0, "token", &source)
                .is_err()
        );
        let store = client.lock().unwrap();
        let held: i64 = store
            .conn
            .query_row(
                "SELECT admission_bytes FROM rcs_media_receive_local WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(held as u64, admission_bytes(100));
        store
            .conn
            .execute(
                "UPDATE rcs_media_receive_local SET media_type='image/jpeg' WHERE message_id=?",
                [id.to_string()],
            )
            .unwrap();
        drop(store);
        let attachment = client
            .import_rcs_media_download(id, 0, "token", &source)
            .unwrap();
        assert_eq!(attachment.plaintext_bytes, 100);
        let store = client.lock().unwrap();
        let prepared: Option<String> = store
            .conn
            .query_row(
                "SELECT prepared_attachment_id FROM rcs_media_receive_local WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            prepared.as_deref(),
            Some(attachment.attachment_id.to_string().as_str())
        );
    }

    #[test]
    fn successor_budget_refusal_keeps_hold_and_reopen_promotes() {
        let (dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
            plaintext_bytes: 1, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
            display_name: "full".into(),
            ..thumb.clone()
        };
        let config;
        let token;
        {
            let mut store = client.lock().unwrap();
            config = store.config.clone();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let tx = conn.transaction().unwrap();
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
                .unwrap();
            token = match admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap() {
                ReceiveDownloadAdmission::Held { token } => token,
                other => panic!("unexpected admission: {other:?}"),
            };
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&full), false, &ctx)
                .unwrap();
            let other = MessageId::new();
            tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [other.to_string()]).unwrap();
            tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes) VALUES(?,0,?,X'00','image/jpeg','other',1,?)",
                params![other.to_string(), device.to_string(), RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES as i64 - 100]).unwrap();
            tx.commit().unwrap();
        }
        let source = dir.path().join("budget-download");
        std::fs::write(&source, [1_u8; 100]).unwrap();
        assert!(
            client
                .import_rcs_media_download(id, 0, &token, &source)
                .is_err()
        );
        let tasks = client.pending_rcs_media_receive_tasks().unwrap();
        let task = tasks.iter().find(|task| task.message_id == id).unwrap();
        assert_eq!(task.media_ref, thumb.media_ref);
        {
            let store = client.lock().unwrap();
            let hold: (i64, Option<String>) = store.conn.query_row(
                "SELECT admission_bytes,admission_token FROM rcs_media_receive_local WHERE message_id=?",
                [id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(hold, (0, Some(token)));
            let demand: i64 = store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM rcs_media_retry_demand WHERE message_id=?",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(demand, 1);
            assert!(
                get_meta(&store.conn, &receive_successor_key(id, 0))
                    .unwrap()
                    .is_some()
            );
        }
        drop(client);
        let reopened = Client::open(config, DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
        let tasks = reopened.pending_rcs_media_receive_tasks().unwrap();
        assert_eq!(
            tasks
                .iter()
                .find(|task| task.message_id == id)
                .unwrap()
                .media_ref,
            full.media_ref
        );
    }

    #[test]
    fn reopen_promotes_successor_without_hold() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let config;
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
            plaintext_bytes: 10, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
            ..thumb.clone()
        };
        {
            let mut store = client.lock().unwrap();
            config = store.config.clone();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let tx = conn.transaction().unwrap();
            record_receive_manifest(&tx, id, device, &[thumb], false, &ctx).unwrap();
            assert!(matches!(
                admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
                ReceiveDownloadAdmission::Held { .. }
            ));
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&full), false, &ctx)
                .unwrap();
            tx.execute("UPDATE rcs_media_receive_local SET admission_token=NULL,admission_bytes=0 WHERE message_id=?", [id.to_string()]).unwrap();
            tx.commit().unwrap();
        }
        drop(client);
        let reopened = Client::open(config, DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
        assert_eq!(
            reopened.pending_rcs_media_receive_tasks().unwrap()[0].media_ref,
            full.media_ref
        );
    }

    #[test]
    fn retry_budget_refusal_keeps_token_and_promotes_newest_on_mark() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
            plaintext_bytes: 1, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
            display_name: "full".into(),
            ..thumb.clone()
        };
        let newer = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"new","key":"bmV3","action_message_id":"a"}"#.into(),
            display_name: "new".into(),
            ..full.clone()
        };
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
            .unwrap();
        mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Failed).unwrap();
        let token = match admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap() {
            ReceiveDownloadAdmission::Held { token } => token,
            other => panic!("unexpected admission: {other:?}"),
        };
        record_receive_manifest(&tx, id, device, &[full], false, &ctx).unwrap();
        let other = MessageId::new();
        tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [other.to_string()]).unwrap();
        tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes) VALUES(?,0,?,X'00','image/jpeg','other',1,?)", params![other.to_string(), device.to_string(), RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES as i64 - 100]).unwrap();
        let before: i64 = tx
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        assert!(
            resize_receive_admission(&tx, id, 0, &token, 100)
                .unwrap()
                .is_none()
        );
        let hold: (i64, Option<String>, Vec<u8>) = tx.query_row("SELECT admission_bytes,admission_token,media_ref FROM rcs_media_receive_local WHERE message_id=?", [id.to_string()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!(hold, (0, Some(token), thumb.media_ref.as_bytes().to_vec()));
        assert_eq!(
            local_receive_usage(&tx).unwrap(),
            RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES - 100
        );
        assert_eq!(
            receive_view(&tx, id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::Failed
        );
        assert!(
            get_meta(&tx, &receive_successor_key(id, 0))
                .unwrap()
                .is_some()
        );
        let demand: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM rcs_media_retry_demand WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(demand, 1);
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            before
        );
        let another = MessageId::new();
        tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [another.to_string()]).unwrap();
        tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes) VALUES(?,0,?,X'00','image/jpeg','another',1)", params![another.to_string(), device.to_string()]).unwrap();
        assert!(matches!(
            admit_receive_download(&tx, device, another, 0, Some(u64::MAX)).unwrap(),
            ReceiveDownloadAdmission::Held { .. }
        ));
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&newer), false, &ctx)
            .unwrap();
        assert!(mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Failed).unwrap());
        assert_eq!(
            receive_view(&tx, id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::Downloading
        );
        let local: Vec<u8> = tx
            .query_row(
                "SELECT media_ref FROM rcs_media_receive_local WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(local, newer.media_ref.as_bytes());
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            before + 1
        );
    }

    #[test]
    fn refused_reservation_does_not_charge_another_slot() {
        let (_dir, client, device) = client();
        let mut store = client.lock().unwrap();
        let (conn, _) = store.parts();
        let tx = conn.transaction().unwrap();
        let first = MessageId::new();
        let pressure = MessageId::new();
        let next = MessageId::new();
        for (id, held, token) in [
            (first, 72_i64, Some("token")),
            (
                pressure,
                RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES as i64 - 100,
                None,
            ),
            (next, 0, None),
        ] {
            tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [id.to_string()]).unwrap();
            tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes,admission_token) VALUES(?,0,?,X'00','image/jpeg','image',1,?,?)", params![id.to_string(),device.to_string(),held,token]).unwrap();
        }
        assert!(
            resize_receive_admission(&tx, first, 0, "token", 100)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            admit_receive_download(&tx, device, next, 0, Some(u64::MAX)).unwrap(),
            ReceiveDownloadAdmission::Held { .. }
        ));
    }

    #[test]
    fn budget_refusal_without_successor_waits_for_failed_mark() {
        for initial in ["downloading", "failed"] {
            let (_dir, client, device) = client();
            let message = rcs_message(device, Direction::Incoming);
            let id = message.record.message_id;
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state,media_type,display_name,plaintext_bytes) VALUES(?,0,?,'image/jpeg','thumb',1)", params![id.to_string(), initial]).unwrap();
            tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes,admission_token) VALUES(?,0,?,X'00','image/jpeg','thumb',1,72,'token')", params![id.to_string(),device.to_string()]).unwrap();
            let other = MessageId::new();
            tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [other.to_string()]).unwrap();
            tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes) VALUES(?,0,?,X'00','image/jpeg','other',1,?)", params![other.to_string(), device.to_string(), RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES as i64 - 100]).unwrap();
            let before: i64 = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            assert!(
                resize_receive_admission(&tx, id, 0, "token", 100)
                    .unwrap()
                    .is_none()
            );
            let token: Option<String> = tx
                .query_row(
                    "SELECT admission_token FROM rcs_media_receive_local WHERE message_id=?",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(token.as_deref(), Some("token"));
            assert_eq!(
                tx.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                    .get::<_, i64>(0))
                    .unwrap(),
                before
            );
            let changed =
                mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Failed).unwrap();
            assert_eq!(changed, initial == "downloading");
            assert_eq!(
                tx.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                    .get::<_, i64>(0))
                    .unwrap(),
                before + i64::from(changed)
            );
        }
    }

    #[test]
    fn marked_successor_obeys_terminal_and_retry_states() {
        for (mark, expected_ref, expected_state, changed) in [
            (
                RcsMediaSyncState::TooLarge,
                false,
                RcsMediaSyncState::TooLarge,
                true,
            ),
            (
                RcsMediaSyncState::QuotaFull,
                true,
                RcsMediaSyncState::QuotaFull,
                true,
            ),
            (
                RcsMediaSyncState::Downloading,
                true,
                RcsMediaSyncState::Downloading,
                false,
            ),
        ] {
            let (_dir, client, device) = client();
            let message = rcs_message(device, Direction::Incoming);
            let id = message.record.message_id;
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let thumb = RcsIncomingAttachment {
                original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
                plaintext_bytes: 10, too_large: false,
                media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
            };
            let full = RcsIncomingAttachment {
                media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
                display_name: "full".into(),
                ..thumb.clone()
            };
            let tx = conn.transaction().unwrap();
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
                .unwrap();
            assert!(matches!(
                admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
                ReceiveDownloadAdmission::Held { .. }
            ));
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&full), false, &ctx)
                .unwrap();
            let before: i64 = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            assert_eq!(
                mark_receive_state(&tx, &ctx, device, id, 0, mark).unwrap(),
                changed
            );
            let after: i64 = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            assert_eq!(after - before, i64::from(changed));
            let local: (Vec<u8>, String, Option<String>) = tx.query_row("SELECT media_ref,display_name,admission_token FROM rcs_media_receive_local WHERE message_id=?", [id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
            assert_eq!(
                local.0,
                if expected_ref {
                    full.media_ref.as_bytes()
                } else {
                    thumb.media_ref.as_bytes()
                }
            );
            assert_eq!(local.1, if expected_ref { "full" } else { "thumb" });
            assert!(local.2.is_none());
            assert_eq!(
                receive_view(&tx, id, 0).unwrap().unwrap().state,
                expected_state
            );
            assert!(
                get_meta(&tx, &receive_successor_key(id, 0))
                    .unwrap()
                    .is_none()
            );
            let demand: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM rcs_media_retry_demand WHERE message_id=?",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(demand, if expected_ref { 1 } else { 0 });
            tx.commit().unwrap();
            drop(store);
            let config = client.lock().unwrap().config.clone();
            drop(client);
            let reopened = Client::open(config, DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
            assert_eq!(
                reopened
                    .rcs_media_receive_view(id, 0)
                    .unwrap()
                    .unwrap()
                    .state,
                expected_state
            );
            let store = reopened.lock().unwrap();
            let count: i64 = store
                .conn
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, after);
        }
    }

    #[test]
    fn quota_mark_from_failed_swaps_once_without_intermediate_checkpoint() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
            plaintext_bytes: 10, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
            display_name: "full".into(),
            ..thumb.clone()
        };
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, &[thumb], false, &ctx).unwrap();
        mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Failed).unwrap();
        assert!(matches!(
            admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
            ReceiveDownloadAdmission::Held { .. }
        ));
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&full), false, &ctx).unwrap();
        let before: i64 = tx
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        assert!(
            mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::QuotaFull).unwrap()
        );
        assert_eq!(
            receive_view(&tx, id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::QuotaFull
        );
        let after: i64 = tx
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        assert_eq!(after, before + 1);
        let task = pending_receive_tasks(&tx, device).unwrap().remove(0);
        assert_eq!(task.media_ref, full.media_ref);
        assert_eq!(task.display_name, full.display_name);
    }

    #[test]
    fn stale_successor_never_overwrites_changed_locator() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
            plaintext_bytes: 10, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","key":"ZnVsbA==","action_message_id":"a"}"#.into(),
            ..thumb.clone()
        };
        let newer = r#"{"media_id":"new","key":"bmV3","action_message_id":"a"}"#;
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
            .unwrap();
        assert!(matches!(
            admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
            ReceiveDownloadAdmission::Held { .. }
        ));
        record_receive_manifest(&tx, id, device, &[full], false, &ctx).unwrap();
        tx.execute("UPDATE rcs_media_receive_local SET media_ref=?,admission_token=NULL,admission_bytes=0 WHERE message_id=?", params![newer.as_bytes(), id.to_string()]).unwrap();
        mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Failed).unwrap();
        let current: Vec<u8> = tx
            .query_row(
                "SELECT media_ref FROM rcs_media_receive_local WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(current, newer.as_bytes());
        assert!(
            get_meta(&tx, &receive_successor_key(id, 0))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn direct_upgrade_discards_staged_successor() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "thumb".into(),
            plaintext_bytes: 10, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let old = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"old","key":"b2xk","action_message_id":"a"}"#.into(),
            ..thumb.clone()
        };
        let new = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"new","key":"bmV3","action_message_id":"a"}"#.into(),
            ..thumb.clone()
        };
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
            .unwrap();
        assert!(matches!(
            admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
            ReceiveDownloadAdmission::Held { .. }
        ));
        record_receive_manifest(&tx, id, device, &[old], false, &ctx).unwrap();
        tx.execute("UPDATE rcs_media_receive_local SET admission_token=NULL,admission_bytes=0 WHERE message_id=?", [id.to_string()]).unwrap();
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&new), false, &ctx).unwrap();
        assert!(
            get_meta(&tx, &receive_successor_key(id, 0))
                .unwrap()
                .is_none()
        );
        mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Failed).unwrap();
        let current: Vec<u8> = tx
            .query_row(
                "SELECT media_ref FROM rcs_media_receive_local WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(current, new.media_ref.as_bytes());
    }

    #[test]
    fn import_rechecks_actual_length_against_local_budget() {
        let (dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let other = MessageId::new();
        {
            let store = client.lock().unwrap();
            let conn = &store.conn;
            insert_message(conn, &message).unwrap();
            for (slot, held, token) in [
                (id, 72_i64, Some("token")),
                (
                    other,
                    RCS_MEDIA_RECEIVE_LOCAL_BUDGET_BYTES as i64 - 100,
                    None,
                ),
            ] {
                conn.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state) VALUES(?,0,'downloading')", [slot.to_string()]).unwrap();
                conn.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes,admission_token) VALUES(?,0,?,X'00','image/jpeg','a.jpg',1,?,?)", params![slot.to_string(), device.to_string(), held, token]).unwrap();
            }
        }
        let source = dir.path().join("download");
        std::fs::write(&source, vec![1; 100]).unwrap();
        assert!(
            client
                .import_rcs_media_download(id, 0, "token", &source)
                .is_err()
        );
        let store = client.lock().unwrap();
        let hold: (i64, Option<String>, Option<String>) = store.conn.query_row("SELECT admission_bytes,admission_token,prepared_attachment_id FROM rcs_media_receive_local WHERE message_id=?", [id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
        assert_eq!(hold, (0, Some("token".into()), None));
        let count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM rcs_media_retry_demand WHERE message_id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let prepared: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM attachments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(prepared, 0);
    }

    #[test]
    fn expired_thumbnail_replay_stays_expired_but_upgrade_revives() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "old".into(),
            plaintext_bytes: 10,
            too_large: false,
            media_ref: r#"{"thumbnail_only":true,"action_message_id":"part"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","action_message_id":"part"}"#.into(),
            ..thumb.clone()
        };
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
            .unwrap();
        mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Expired).unwrap();
        let before: i64 = tx
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        record_receive_manifest(&tx, id, device, &[thumb], false, &ctx).unwrap();
        assert_eq!(
            receive_view(&tx, id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::Expired
        );
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            before
        );
        record_receive_manifest(&tx, id, device, &[full], false, &ctx).unwrap();
        assert_eq!(
            receive_view(&tx, id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::Downloading
        );
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            before + 1
        );
    }

    #[test]
    fn legacy_sibling_locator_allows_proven_upgrade() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0, media_type: "image/jpeg".into(), display_name: "a".into(),
            plaintext_bytes: 10, too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let sibling = RcsIncomingAttachment {
            original_index: 1,
            display_name: "b".into(),
            media_ref: r#"{"media_id":"b","key":"YmJi"}"#.into(),
            ..thumb.clone()
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"a","key":"YWFh","action_message_id":"a"}"#.into(),
            ..thumb.clone()
        };
        let sibling_replay = RcsIncomingAttachment {
            display_name: "resolved".into(),
            media_ref: r#"{"media_id":"b","key":"YmJi","action_message_id":"b"}"#.into(),
            ..sibling.clone()
        };
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, &[thumb, sibling.clone()], false, &ctx).unwrap();
        mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::Expired).unwrap();
        record_receive_manifest(
            &tx,
            id,
            device,
            &[full.clone(), sibling_replay],
            false,
            &ctx,
        )
        .unwrap();
        let mut tasks = pending_receive_tasks(&tx, device).unwrap();
        tasks.sort_by_key(|task| task.attachment_index);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].media_ref, full.media_ref);
        assert_eq!(tasks[1].media_ref, sibling.media_ref);
        assert_eq!(tasks[1].display_name, sibling.display_name);
    }

    #[test]
    fn held_successor_is_promoted_on_failure_or_expiry() {
        for state in [RcsMediaSyncState::Failed, RcsMediaSyncState::Expired] {
            let (_dir, client, device) = client();
            let message = rcs_message(device, Direction::Incoming);
            let id = message.record.message_id;
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let thumb = RcsIncomingAttachment {
                original_index: 0,
                media_type: "image/jpeg".into(),
                display_name: "thumb".into(),
                plaintext_bytes: 10,
                too_large: false,
                media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
            };
            let full = RcsIncomingAttachment {
                media_type: "image/png".into(),
                display_name: "full".into(),
                plaintext_bytes: 20,
                media_ref: r#"{"media_id":"full","action_message_id":"a"}"#.into(),
                ..thumb.clone()
            };
            let tx = conn.transaction().unwrap();
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
                .unwrap();
            assert!(matches!(
                admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
                ReceiveDownloadAdmission::Held { .. }
            ));
            record_receive_manifest(&tx, id, device, std::slice::from_ref(&full), false, &ctx)
                .unwrap();
            assert_eq!(
                pending_receive_tasks(&tx, device).unwrap()[0].media_ref,
                thumb.media_ref
            );
            assert!(!mark_receive_state(&tx, &ctx, device, id, 0, state).unwrap());
            let task = pending_receive_tasks(&tx, device).unwrap().remove(0);
            assert_eq!(task.media_ref, full.media_ref);
            assert_eq!(task.display_name, full.display_name);
            assert_eq!(task.media_type, full.media_type);
            assert_eq!(task.plaintext_bytes, full.plaintext_bytes);
            assert_eq!(task.state, RcsMediaSyncState::Downloading);
        }
    }

    #[test]
    fn prepared_thumbnail_discards_held_successor() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        let thumb = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "thumb".into(),
            plaintext_bytes: 10,
            too_large: false,
            media_ref: r#"{"media_id":"thumb","key":"dGh1bWI=","thumbnail_only":true,"action_message_id":"a"}"#.into(),
        };
        let full = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full","action_message_id":"a"}"#.into(),
            ..thumb.clone()
        };
        let tx = conn.transaction().unwrap();
        record_receive_manifest(&tx, id, device, std::slice::from_ref(&thumb), false, &ctx)
            .unwrap();
        let token = match admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap() {
            ReceiveDownloadAdmission::Held { token } => token,
            other => panic!("unexpected admission: {other:?}"),
        };
        record_receive_manifest(&tx, id, device, &[full], false, &ctx).unwrap();
        let key = receive_successor_key(id, 0);
        assert!(get_meta(&tx, &key).unwrap().is_some());
        assert!(bind_prepared_receive_attachment(&tx, id, 0, &token, AttachmentId::new()).unwrap());
        assert!(get_meta(&tx, &key).unwrap().is_none());
        assert_eq!(
            pending_receive_tasks(&tx, device).unwrap()[0].media_ref,
            thumb.media_ref
        );
    }

    #[test]
    fn receive_manifest_rejects_partial_and_mismatched_slot_sets_atomically() {
        let mut mismatches = Vec::new();
        for (case, (old_refs, new_refs, expected_refs)) in [
            (
                vec![r#"{"media_id":"b","key":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","mime":"image/jpeg","size":10,"name":"b.jpg"}"#],
                vec![
                    r#"{"action_message_id":"a"}"#,
                    r#"{"action_message_id":"b"}"#,
                ],
                vec![r#"{"media_id":"b","key":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","mime":"image/jpeg","size":10,"name":"b.jpg"}"#],
            ),
            (
                vec![r#"{"thumbnail_only":true,"action_message_id":"b"}"#],
                vec![
                    r#"{"action_message_id":"a"}"#,
                    r#"{"action_message_id":"b"}"#,
                ],
                vec![r#"{"thumbnail_only":true,"action_message_id":"b"}"#],
            ),
            (
                vec![
                    r#"{"thumbnail_only":true,"action_message_id":"a"}"#,
                    r#"{"thumbnail_only":true,"action_message_id":"b"}"#,
                ],
                vec![
                    r#"{"action_message_id":"a"}"#,
                    r#"{"action_message_id":"b"}"#,
                ],
                vec![
                    r#"{"action_message_id":"a"}"#,
                    r#"{"action_message_id":"b"}"#,
                ],
            ),
            (
                vec![
                    r#"{"thumbnail_only":true,"action_message_id":"a"}"#,
                    r#"{"thumbnail_only":true,"action_message_id":"b"}"#,
                ],
                vec![
                    r#"{"action_message_id":"a"}"#,
                    r#"{"action_message_id":"c"}"#,
                ],
                vec![
                    r#"{"thumbnail_only":true,"action_message_id":"a"}"#,
                    r#"{"thumbnail_only":true,"action_message_id":"b"}"#,
                ],
            ),
            (
                vec![r#"{"thumbnail_only":true,"media_id":"a"}"#],
                vec![r#"{"media_id":"b"}"#],
                vec![r#"{"thumbnail_only":true,"media_id":"a"}"#],
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let (_dir, client, device) = client();
            let message = rcs_message(device, Direction::Incoming);
            let id = message.record.message_id;
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let attachments = |refs: Vec<&str>| {
                refs.into_iter()
                    .enumerate()
                    .map(|(index, media_ref)| RcsIncomingAttachment {
                        original_index: index as u32,
                        media_type: "image/jpeg".into(),
                        display_name: "image.jpg".into(),
                        plaintext_bytes: 10,
                        too_large: false,
                        media_ref: media_ref.into(),
                    })
                    .collect::<Vec<_>>()
            };
            let tx = conn.transaction().unwrap();
            record_receive_manifest(&tx, id, device, &attachments(old_refs), false, &ctx).unwrap();
            if case == 0 {
                tx.execute(
                    "UPDATE rcs_media_receive SET state='failed' WHERE message_id=?",
                    [id.to_string()],
                )
                .unwrap();
            }
            let before: i64 = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            let mut new = attachments(new_refs);
            if case == 3 {
                new[0].display_name = "changed.jpg".into();
            }
            record_receive_manifest(&tx, id, device, &new, false, &ctx).unwrap();
            let mut statement = tx
                .prepare("SELECT media_ref FROM rcs_media_receive_local WHERE message_id=? ORDER BY attachment_index")
                .unwrap();
            let actual_refs = statement
                .query_map([id.to_string()], |row| row.get::<_, Vec<u8>>(0))
                .unwrap()
                .map(|value| String::from_utf8(value.unwrap()).unwrap())
                .collect::<Vec<_>>();
            if case == 0 {
                assert_eq!(
                    receive_view(&tx, id, 0).unwrap().unwrap().state,
                    RcsMediaSyncState::Failed
                );
            }
            if case == 3 {
                let name: String = tx
                    .query_row(
                        "SELECT display_name FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=0",
                        [id.to_string()],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(name, "image.jpg");
            }
            let after: i64 = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            if actual_refs != expected_refs || before != after {
                mismatches.push((
                    expected_refs,
                    actual_refs,
                    before,
                    after,
                ));
            }
        }
        assert!(mismatches.is_empty(), "manifest mismatches: {mismatches:?}");
    }

    #[test]
    fn receive_manifest_ref_requires_thumbnail_upgrade_identity() {
        let mut mismatches = Vec::new();
        for (old_ref, new_ref, old_type, new_type, expected) in [
            (
                r#"{"media_id":"old"}"#,
                r#"{"media_id":"new"}"#,
                "image/jpeg",
                "image/jpeg",
                false,
            ),
            (
                r#"{"thumbnail_only":true,"media_id":"old"}"#,
                r#"{"thumbnail_only":true,"media_id":"new"}"#,
                "image/jpeg",
                "image/jpeg",
                false,
            ),
            (
                r#"{"thumbnail_only":true,"media_id":"old"}"#,
                r#"{"media_id":"new"}"#,
                "image/jpeg",
                "image/png",
                false,
            ),
            (
                r#"{"thumbnail_only":true,"action_message_id":"a"}"#,
                r#"{"action_message_id":"b"}"#,
                "image/jpeg",
                "image/jpeg",
                false,
            ),
            (
                r#"{"thumbnail_only":true,"action_message_id":"a"}"#,
                r#"{"action_message_id":"a"}"#,
                "image/jpeg",
                "image/png",
                true,
            ),
        ] {
            let (_dir, client, device) = client();
            let message = rcs_message(device, Direction::Incoming);
            let id = message.record.message_id;
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            let old = RcsIncomingAttachment {
                original_index: 0,
                media_type: old_type.into(),
                display_name: "old".into(),
                plaintext_bytes: 10,
                too_large: false,
                media_ref: old_ref.into(),
            };
            let new = RcsIncomingAttachment {
                original_index: 0,
                media_type: new_type.into(),
                display_name: "new".into(),
                plaintext_bytes: 20,
                too_large: false,
                media_ref: new_ref.into(),
            };
            let tx = conn.transaction().unwrap();
            record_receive_manifest(&tx, id, device, &[old], false, &ctx).unwrap();
            record_receive_manifest(&tx, id, device, &[new], false, &ctx).unwrap();
            let task = pending_receive_tasks(&tx, device).unwrap().remove(0);
            if task.media_ref != if expected { new_ref } else { old_ref }
                || task.media_type != if expected { new_type } else { old_type }
            {
                mismatches.push((old_ref, new_ref, old_type, new_type));
            }
            let view = receive_view(&tx, id, 0).unwrap().unwrap();
            assert_eq!(view.media_type, old_type);
            assert_eq!(view.display_name, "old");
            assert_eq!(view.plaintext_bytes, 10);
        }
        assert!(mismatches.is_empty(), "incorrect upgrades: {mismatches:?}");
    }

    #[test]
    fn too_large_receive_mark_releases_hold_and_enqueues_checkpoint() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        conn.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state,media_type,display_name,plaintext_bytes) VALUES(?,0,'downloading','image/jpeg','a.jpg',42)", [id.to_string()]).unwrap();
        conn.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,admission_bytes,admission_token) VALUES(?,0,?,?,'image/jpeg','a.jpg',42,100,'held')", params![id.to_string(), device.to_string(), b"ref".as_slice()]).unwrap();
        let tx = conn.transaction().unwrap();
        let outbox_before: i64 = tx
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        assert!(mark_receive_state(&tx, &ctx, device, id, 0, RcsMediaSyncState::TooLarge).unwrap());
        let mut stmt = tx
            .prepare("SELECT plain FROM outbox ORDER BY seq LIMIT -1 OFFSET ?")
            .unwrap();
        let events: Vec<PrivatePayload> = stmt
            .query_map([outbox_before], |row| row.get::<_, Vec<u8>>(0))
            .unwrap()
            .map(|row| serde_json::from_slice(&row.expect("outbox row")).expect("outbox payload"))
            .collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], PrivatePayload::RcsMediaState {
            message_id, attachment_index: 0, state: RcsMediaSyncState::TooLarge, ..
        } if *message_id == id));
        assert_eq!(
            receive_view(&tx, id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::TooLarge
        );
        let hold: (i64, Option<String>) = tx.query_row("SELECT admission_bytes,admission_token FROM rcs_media_receive_local WHERE message_id=?", [id.to_string()], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(hold, (0, None));
    }

    #[test]
    fn repeated_receive_state_clears_admission_without_duplicate_checkpoint() {
        for state in [RcsMediaSyncState::Failed, RcsMediaSyncState::QuotaFull] {
            let (_dir, client, device) = client();
            let message = rcs_message(device, Direction::Incoming);
            let id = message.record.message_id;
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            conn.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state,media_type,display_name,plaintext_bytes) VALUES(?,0,'downloading','image/jpeg','a.jpg',42)", [id.to_string()]).unwrap();
            conn.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes) VALUES(?,0,?,?,'image/jpeg','a.jpg',42)", params![id.to_string(), device.to_string(), b"ref".as_slice()]).unwrap();
            let tx = conn.transaction().unwrap();
            mark_receive_state(&tx, &ctx, device, id, 0, state).unwrap();
            assert!(pending_receive_tasks(&tx, device).unwrap().is_empty());
            apply_demand(&tx, device, id, device, &[0], false).unwrap();
            assert!(matches!(
                admit_receive_download(&tx, device, id, 0, Some(u64::MAX)).unwrap(),
                ReceiveDownloadAdmission::Held { .. }
            ));
            assert_eq!(pending_receive_tasks(&tx, device).unwrap().len(), 1);
            mark_receive_state(&tx, &ctx, device, id, 0, state).unwrap();
            assert!(pending_receive_tasks(&tx, device).unwrap().is_empty());
            let admission: (i64, Option<String>) = tx.query_row("SELECT admission_bytes,admission_token FROM rcs_media_receive_local WHERE message_id=?", [id.to_string()], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
            assert_eq!(admission, (0, None));
            let count: i64 = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn stale_receive_failure_cannot_regress_a_stored_descriptor() {
        let (_dir, client, _device) = client();
        let gateway = DeviceId::new();
        let message = rcs_message(gateway, Direction::Incoming);
        let message_id = message.record.message_id;
        let store = client.lock().unwrap();
        let conn = &store.conn;
        insert_message(conn, &message).unwrap();
        let stored = descriptor(AttachmentId::new());
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::Stored,
                None,
                Some(&stored),
            )
            .unwrap(),
            None,
        );

        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::Failed,
                None,
                None,
            )
            .unwrap(),
            None,
        );
        let state: String = conn
            .query_row(
                "SELECT state FROM rcs_media_receive WHERE message_id=? AND attachment_index=0",
                [message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, RcsMediaSyncState::Stored.code());
    }

    #[test]
    fn stored_receive_objects_release_the_pending_ciphertext_budget() {
        let (_dir, client, device) = client();
        let mut store = client.lock().unwrap();
        let tx = store.conn.transaction().unwrap();
        let message = MessageId::new();
        let media = descriptor(AttachmentId::new());
        assert!(store_remote_media(&tx, std::slice::from_ref(&media)).unwrap());
        tx.execute("INSERT INTO rcs_media_receive(message_id,attachment_index,state,attachment_id) VALUES(?,0,'failed',?)",
            params![message.to_string(), media.attachment_id.to_string()]).unwrap();
        tx.execute("INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes,prepared_attachment_id) VALUES(?,0,?,X'00','image/png','image.png',1,?)",
            params![message.to_string(), device.to_string(), media.attachment_id.to_string()]).unwrap();
        assert_eq!(local_receive_usage(&tx).unwrap(), media.ciphertext_bytes);
        tx.execute(
            "UPDATE rcs_media_receive SET state='stored' WHERE message_id=?",
            [message.to_string()],
        )
        .unwrap();
        assert_eq!(
            local_receive_usage(&tx).unwrap(),
            0,
            "hosted Stored objects are not pending receive work"
        );
    }

    #[test]
    fn receive_states_have_their_attachment_shape_and_authority() {
        let (_dir, client, _device) = client();
        let gateway = DeviceId::new();
        let message = rcs_message(gateway, Direction::Incoming);
        let message_id = message.record.message_id;
        let store = client.lock().unwrap();
        let conn = &store.conn;
        insert_message(conn, &message).unwrap();
        let media = descriptor(AttachmentId::new());
        let invalid = [
            // Stored without its descriptor.
            (RcsMediaSyncState::Stored, None, None, gateway),
            // A descriptor on a non-stored state.
            (RcsMediaSyncState::Downloading, Some(&media), None, gateway),
            // Outgoing state on an incoming message.
            (RcsMediaSyncState::Sent, None, None, gateway),
            // Not-sent without a reason.
            (RcsMediaSyncState::NotSent, None, None, gateway),
            // Wrong producer.
            (RcsMediaSyncState::Downloading, None, None, DeviceId::new()),
        ];
        for (state, attachment, reason, producer) in invalid {
            assert_eq!(
                apply_state(conn, producer, message_id, 0, state, reason, attachment).unwrap(),
                Some(QuarantineReason::InvalidPayload),
                "{state:?}"
            );
        }
        assert_eq!(
            apply_state(
                conn,
                gateway,
                message_id,
                0,
                RcsMediaSyncState::TooLarge,
                None,
                None
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn outgoing_status_is_recorded_per_attachment_and_refuses_receive_states() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment_id = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id,
            pending: true,
        });
        let message_id = message.record.message_id;
        let store = client.lock().unwrap();
        let conn = &store.conn;
        insert_message(conn, &message).unwrap();
        let command_id = CommandId::new();
        let payload = PrivatePayload::SendCommand {
            message: message.clone(),
            expected_member_revision: None,
            group_create: None,
        };
        conn.execute(
            "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,1,'sim',?,0)",
            params![command_id.to_string(), json(&payload).unwrap()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?,0,?,'pending','tmp')",
            params![command_id.to_string(), attachment_id.to_string()],
        )
        .unwrap();
        record_command(conn, command_id, message_id, device).unwrap();
        assert_eq!(
            apply_state(
                conn,
                device,
                message_id,
                0,
                RcsMediaSyncState::Sending,
                None,
                None
            )
            .unwrap(),
            None
        );
        assert_eq!(
            apply_state(
                conn,
                device,
                message_id,
                0,
                RcsMediaSyncState::NotSent,
                Some(RcsMediaNotSentReason::NotAllowedMime),
                None
            )
            .unwrap(),
            None
        );
        let (state, reason): (String, Option<String>) = conn
            .query_row(
                "SELECT state,reason FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (state.as_str(), reason.as_deref()),
            ("not_sent", Some("not_allowed_mime"))
        );
        assert_eq!(
            apply_state(
                conn,
                device,
                message_id,
                0,
                RcsMediaSyncState::Sending,
                None,
                None
            )
            .unwrap(),
            None
        );
        let attacker = DeviceId::new();
        assert_eq!(
            apply_state(
                conn,
                attacker,
                message_id,
                0,
                RcsMediaSyncState::Sent,
                None,
                None
            )
            .unwrap(),
            Some(QuarantineReason::InvalidPayload)
        );
        assert_eq!(
            apply_state(
                conn,
                device,
                message_id,
                0,
                RcsMediaSyncState::Downloading,
                None,
                None
            )
            .unwrap(),
            Some(QuarantineReason::InvalidPayload)
        );
    }

    #[test]
    fn receipt_confirms_an_already_accepted_slot() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        let plan = plan_expansion("", &[attachment]).unwrap();
        let tx = conn.transaction().unwrap();
        materialize(&tx, command, &plan).unwrap();
        tx.execute(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
        emit_rcs_media_state(&tx, &ctx, command, 0, RcsMediaSyncState::Sending, None).unwrap();
        set_meta(&tx, &confirmation_key(command, 0), "1").unwrap();
        apply_echo_receipt(
            &tx,
            &ctx,
            command,
            0,
            message.record.message_id,
            RcsProjectedStatus::Sent,
        )
        .unwrap();
        let state: String = tx
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "sent");
        assert_eq!(get_meta(&tx, &confirmation_key(command, 0)).unwrap(), None);
        assert!(
            !apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Sent
            )
            .unwrap()
            .0
        );
        assert!(
            apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Failed
            )
            .unwrap()
            .0
        );
        assert!(
            apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Delivered
            )
            .unwrap()
            .0
        );
        assert!(
            !apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Failed
            )
            .unwrap()
            .0
        );
        let state: String = tx
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "sent");
    }

    #[test]
    fn verified_receipt_before_ack_does_not_create_marker_or_checkpoint() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        let before;
        {
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            record_command(conn, command, message.record.message_id, device).unwrap();
            let tx = conn.transaction().unwrap();
            materialize(&tx, command, &plan_expansion("", &[attachment]).unwrap()).unwrap();
            mark_uploading(&tx, command, 0).unwrap();
            mark_reference_ready(&tx, command, 0, "{\"media_id\":\"m\"}", 1_000).unwrap();
            assert_eq!(
                issue_permit(&tx, command, 0, 1_000).unwrap(),
                PermitDecision::Issued
            );
            record_commit(&tx, command, 0).unwrap();
            emit_rcs_media_state(&tx, &ctx, command, 0, RcsMediaSyncState::Sending, None).unwrap();
            apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Sent,
            )
            .unwrap();
            before = tx
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap();
            tx.commit().unwrap();
        }
        client.record_rcs_media_outcome(command, 0, "ok").unwrap();
        let store = client.lock().unwrap();
        assert_eq!(
            get_meta(&store.conn, &confirmation_key(command, 0)).unwrap(),
            None
        );
        let after: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        assert_eq!(after, before);
        assert_eq!(state_of(&store.conn, command, 0), "accepted");
    }

    #[test]
    fn legacy_album_receipt_does_not_count_as_verified_evidence() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachments = [AttachmentId::new(), AttachmentId::new()];
        for attachment_id in attachments {
            message.record.attachments.push(AttachmentReference {
                attachment_id,
                pending: true,
            });
        }
        let command = CommandId::new();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        let tx = conn.transaction().unwrap();
        materialize(&tx, command, &plan_expansion("", &attachments).unwrap()).unwrap();
        tx.execute(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
        for index in 0..2 {
            emit_rcs_media_state(&tx, &ctx, command, index, RcsMediaSyncState::Sending, None)
                .unwrap();
        }
        set_meta(&tx, &format!("rcs-media-receipt:{command}:0"), "3").unwrap();
        let (_, aggregate) = apply_echo_receipt(
            &tx,
            &ctx,
            command,
            1,
            message.record.message_id,
            RcsProjectedStatus::Read,
        )
        .unwrap();
        assert_eq!(aggregate, None);
        let old_slot: String = tx
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(old_slot, "sending");
        let (_, aggregate) = apply_echo_receipt(
            &tx,
            &ctx,
            command,
            0,
            message.record.message_id,
            RcsProjectedStatus::Read,
        )
        .unwrap();
        assert_eq!(aggregate, Some(RcsMessageStatus::Read));
        assert_eq!(
            get_meta(&tx, &format!("rcs-media-receipt:{command}:0"))
                .unwrap()
                .as_deref(),
            Some("3")
        );
    }

    #[test]
    fn legacy_read_does_not_block_verified_failure() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        let tx = conn.transaction().unwrap();
        materialize(&tx, command, &plan_expansion("", &[attachment]).unwrap()).unwrap();
        tx.execute(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
        emit_rcs_media_state(&tx, &ctx, command, 0, RcsMediaSyncState::Sent, None).unwrap();
        set_meta(&tx, &format!("rcs-media-receipt:{command}:0"), "3").unwrap();
        assert!(
            apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Failed
            )
            .unwrap()
            .0
        );
        let state: String = tx
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "send_failed");
        assert_eq!(
            get_meta(&tx, &format!("rcs-media-receipt:{command}:0"))
                .unwrap()
                .as_deref(),
            Some("3")
        );
    }

    #[test]
    fn newer_sent_supersedes_failure_without_older_failure_replay() {
        let (_producer_dir, producer, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        message.record.attachments.push(AttachmentReference {
            attachment_id: AttachmentId::new(),
            pending: true,
        });
        let command = CommandId::new();
        let delivered_state = {
            let mut store = producer.lock().unwrap();
            let (conn, ctx) = store.parts();
            insert_message(conn, &message).unwrap();
            record_command(conn, command, message.record.message_id, device).unwrap();
            let tx = conn.transaction().unwrap();
            materialize(
                &tx,
                command,
                &plan_expansion("", &[message.record.attachments[0].attachment_id]).unwrap(),
            )
            .unwrap();
            tx.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            emit_rcs_media_state(&tx, &ctx, command, 0, RcsMediaSyncState::SendFailed, None)
                .unwrap();
            apply_echo_receipt(
                &tx,
                &ctx,
                command,
                0,
                message.record.message_id,
                RcsProjectedStatus::Delivered,
            )
            .unwrap();
            let plain: Vec<u8> = tx
                .query_row(
                    "SELECT plain FROM outbox ORDER BY seq DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let PrivatePayload::RcsMediaState { state, .. } = decode(&plain).unwrap() else {
                panic!("expected media checkpoint")
            };
            assert_eq!(state, RcsMediaSyncState::Sent);
            state
        };
        let (_replica_dir, replica, _) = client();
        let store = replica.lock().unwrap();
        let conn = &store.conn;
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        for (sequence, state) in [
            (10, RcsMediaSyncState::SendFailed),
            (11, delivered_state),
            (9, RcsMediaSyncState::SendFailed),
        ] {
            apply_authenticated_state(
                conn,
                device,
                sequence,
                message.record.message_id,
                0,
                state,
                None,
                StateContent {
                    attachment: None,
                    metadata: None,
                },
            )
            .unwrap();
        }
        let state: String = conn
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "sent");
    }

    #[test]
    fn outgoing_checkpoint_repeats_terminal_projection_instead_of_stale_sending() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        message.record.attachments.push(AttachmentReference {
            attachment_id: AttachmentId::new(),
            pending: true,
        });
        let command = CommandId::new();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        emit_rcs_media_state(conn, &ctx, command, 0, RcsMediaSyncState::Sent, None).unwrap();
        emit_rcs_media_state(conn, &ctx, command, 0, RcsMediaSyncState::Sending, None).unwrap();
        let plain: Vec<u8> = conn
            .query_row(
                "SELECT plain FROM outbox ORDER BY seq DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let payload: PrivatePayload = decode(&plain).unwrap();
        assert!(matches!(
            payload,
            PrivatePayload::RcsMediaState {
                state: RcsMediaSyncState::Sent,
                ..
            }
        ));
    }

    #[test]
    fn state_for_an_unknown_message_is_quarantined() {
        let (_dir, client, device) = client();
        let store = client.lock().unwrap();
        assert_eq!(
            apply_state(
                &store.conn,
                device,
                MessageId::new(),
                0,
                RcsMediaSyncState::Downloading,
                None,
                None
            )
            .unwrap(),
            Some(QuarantineReason::InvalidPayload)
        );
    }

    #[test]
    fn deferred_stored_evidence_survives_newer_failure_in_both_arrival_orders() {
        for stored_first in [true, false] {
            let (_dir, client, _device) = client();
            let gateway = DeviceId::new();
            let message = rcs_message(gateway, Direction::Incoming);
            let message_id = message.record.message_id;
            let stored = descriptor(AttachmentId::new());
            let store = client.lock().unwrap();
            let conn = &store.conn;
            let stored_event = || {
                apply_authenticated_state(
                    conn,
                    gateway,
                    1,
                    message_id,
                    1,
                    RcsMediaSyncState::Stored,
                    None,
                    StateContent {
                        attachment: Some(&stored),
                        metadata: None,
                    },
                )
                .unwrap()
            };
            let failed_event = || {
                apply_authenticated_state(
                    conn,
                    gateway,
                    2,
                    message_id,
                    1,
                    RcsMediaSyncState::Failed,
                    None,
                    StateContent {
                        attachment: None,
                        metadata: None,
                    },
                )
                .unwrap()
            };
            if stored_first {
                assert_eq!(stored_event(), None);
                assert_eq!(failed_event(), None);
            } else {
                assert_eq!(failed_event(), None);
                assert_eq!(stored_event(), None);
            }
            insert_message(conn, &message).unwrap();
            reconcile_staged_states(conn, message_id).unwrap();
            let row: (String, Option<String>) = conn
                .query_row(
                    "SELECT state,attachment_id FROM rcs_media_receive WHERE message_id=? AND attachment_index=1",
                    [message_id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                row,
                (
                    RcsMediaSyncState::Stored.code().into(),
                    Some(stored.attachment_id.to_string())
                )
            );
        }
    }

    #[test]
    fn conflicting_deferred_descriptor_isolated_from_parent_projection() {
        let (_dir, client, _device) = client();
        let gateway = DeviceId::new();
        let message = rcs_message(gateway, Direction::Incoming);
        let message_id = message.record.message_id;
        let id = AttachmentId::new();
        let established = descriptor(id);
        let mut conflict = established.clone();
        conflict.remote_object_id = uuid::Uuid::new_v4().to_string();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        assert!(store_remote_media(conn, std::slice::from_ref(&established)).unwrap());
        assert_eq!(
            apply_authenticated_state(
                conn,
                gateway,
                1,
                message_id,
                0,
                RcsMediaSyncState::Stored,
                None,
                StateContent {
                    attachment: Some(&conflict),
                    metadata: None,
                },
            )
            .unwrap(),
            None
        );
        assert_eq!(insert_message(conn, &message).unwrap(), Inserted::New);
        reconcile_staged_states(conn, message_id).unwrap();
        assert!(load_message(conn, message_id).unwrap().is_some());
        assert!(
            conn.query_row(
                "SELECT 1 FROM rcs_media_receive WHERE message_id=?",
                [message_id.to_string()],
                |_| Ok(()),
            )
            .optional()
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn pending_state_capacity_allows_existing_keys_and_rejects_new_ones() {
        let (_dir, client, _device) = client();
        let producer = DeviceId::new();
        let parent = rcs_message(DeviceId::new(), Direction::Incoming);
        let existing_message = parent.record.message_id;
        let new_message = MessageId::new();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        conn.execute(
            "INSERT INTO pending_rcs_media_states(producer_device_id,message_id,attachment_index,nonterminal_sequence,nonterminal_state) VALUES(?,?,0,1,'downloading')",
            params![producer.to_string(), existing_message.to_string()],
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE rows(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM rows WHERE value<?) INSERT INTO pending_rcs_media_states(producer_device_id,message_id,attachment_index) SELECT ?,printf('dummy-%d',value),0 FROM rows",
            params![PENDING_RCS_MEDIA_STATE_BUDGET - 1, producer.to_string()],
        )
        .unwrap();
        assert_eq!(
            apply_authenticated_state(
                conn,
                producer,
                2,
                existing_message,
                0,
                RcsMediaSyncState::Failed,
                None,
                StateContent {
                    attachment: None,
                    metadata: None
                },
            )
            .unwrap(),
            None
        );
        assert_eq!(
            apply_authenticated_state(
                conn,
                producer,
                1,
                new_message,
                0,
                RcsMediaSyncState::Failed,
                None,
                StateContent {
                    attachment: None,
                    metadata: None
                },
            )
            .unwrap(),
            Some(QuarantineReason::InvalidPayload)
        );
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM pending_rcs_media_states", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, PENDING_RCS_MEDIA_STATE_BUDGET);
        let clocks: i64 = conn
            .query_row("SELECT COUNT(*) FROM rcs_media_state_clocks", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(clocks, 0);
        assert_eq!(insert_message(conn, &parent).unwrap(), Inserted::New);
        reconcile_staged_states(conn, existing_message).unwrap();
        assert_eq!(
            apply_authenticated_state(
                conn,
                producer,
                1,
                new_message,
                0,
                RcsMediaSyncState::Failed,
                None,
                StateContent {
                    attachment: None,
                    metadata: None
                },
            )
            .unwrap(),
            None,
            "discarding the denied producer candidate frees one global slot"
        );
    }

    #[test]
    fn outgoing_state_waits_for_command_authority_and_terminal_does_not_regress() {
        let (_dir, client, _device) = client();
        let composer = DeviceId::new();
        let gateway = DeviceId::new();
        let attacker = DeviceId::new();
        let mut message = rcs_message(composer, Direction::Outgoing);
        message.record.attachments.push(AttachmentReference {
            attachment_id: AttachmentId::new(),
            pending: true,
        });
        let message_id = message.record.message_id;
        let store = client.lock().unwrap();
        let conn = &store.conn;
        for producer in [attacker, gateway] {
            assert_eq!(
                apply_authenticated_state(
                    conn,
                    producer,
                    2,
                    message_id,
                    0,
                    RcsMediaSyncState::Sent,
                    None,
                    StateContent {
                        attachment: None,
                        metadata: None
                    },
                )
                .unwrap(),
                None
            );
        }
        assert_eq!(insert_message(conn, &message).unwrap(), Inserted::New);
        reconcile_staged_states(conn, message_id).unwrap();
        assert_eq!(insert_message(conn, &message).unwrap(), Inserted::Same);
        reconcile_staged_states(conn, message_id).unwrap();
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pending_rcs_media_states WHERE message_id=?",
                [message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            pending, 2,
            "a parent alone does not establish outgoing authority"
        );
        record_command(conn, CommandId::new(), message_id, gateway).unwrap();
        reconcile_staged_states(conn, message_id).unwrap();
        assert_eq!(
            apply_authenticated_state(
                conn,
                gateway,
                1,
                message_id,
                0,
                RcsMediaSyncState::Sending,
                None,
                StateContent {
                    attachment: None,
                    metadata: None
                },
            )
            .unwrap(),
            None
        );
        let state: String = conn
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, RcsMediaSyncState::Sent.code());
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pending_rcs_media_states WHERE message_id=?",
                [message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            pending, 0,
            "authorized and denied candidates are both reconciled"
        );
    }

    #[test]
    fn caption_ledger_eligibility_waits_for_all_attachments_and_requires_accepted() {
        let mut conn = ledger();
        let command = CommandId::new();
        let attachments = [AttachmentId::new(), AttachmentId::new()];
        let plan = plan_expansion("hello caption", &attachments).unwrap();
        step(&mut conn, |tx| {
            assert!(materialize_with_caption(tx, command, &plan, true)?);
            // Replayed admission is idempotent and does not replace the caption row.
            assert!(!materialize_with_caption(tx, command, &plan, true)?);
            Ok(())
        })
        .unwrap();
        let cap = caption_row(&conn, command).unwrap().unwrap();
        assert_eq!(cap.state, CaptionState::Pending);
        assert!(plan.iter().all(|p| p.tmp_id != cap.tmp_id));
        assert!(!has_pending_caption(&conn, command).unwrap());

        // Accept attachment 0; attachment 1 is still pending -> caption is NOT yet eligible.
        drive_to_reference_ready(&mut conn, command, 0, 1_000);
        step(&mut conn, |tx| issue_permit(tx, command, 0, 1_100)).unwrap();
        step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
        step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")).unwrap();
        assert!(!has_pending_caption(&conn, command).unwrap());

        // Refuse attachment 1 with too_large -> all attachments terminal, >= 1 accepted -> eligible!
        step(&mut conn, |tx| mark_uploading(tx, command, 1)).unwrap();
        step(&mut conn, |tx| record_outcome(tx, command, 1, "too_large")).unwrap();
        assert!(has_pending_caption(&conn, command).unwrap());
    }

    #[test]
    fn caption_transitions_to_refused_on_members_changed_and_zero_accepted_terminal_states() {
        // 1. members_changed on attachment 1 after attachment 0 was accepted -> caption refused.
        {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new(), AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            drive_to_reference_ready(&mut conn, command, 0, 1_000);
            step(&mut conn, |tx| issue_permit(tx, command, 0, 1_100)).unwrap();
            step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
            step(&mut conn, |tx| record_outcome(tx, command, 0, "ok")).unwrap();
            step(&mut conn, |tx| mark_uploading(tx, command, 1)).unwrap();
            let report = step(&mut conn, |tx| {
                record_outcome(tx, command, 1, "members_changed")
            })
            .unwrap();
            assert!(report.caption_refused_with_accepted_attachment);
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::Refused
            );
            assert!(!has_pending_caption(&conn, command).unwrap());
        }

        // 2. Single attachment terminal with not_allowed_mime / too_large / rejected -> caption refused.
        for code in ["not_allowed_mime", "too_large", "rejected"] {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
            step(&mut conn, |tx| record_outcome(tx, command, 0, code)).unwrap();
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::Refused,
                "{code}"
            );
        }

        // 3. 3x upload failure cap -> attachment refused, zero accepted -> caption refused.
        {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            for _ in 0..MAX_PRE_PERMIT_UPLOAD_FAILURES {
                step(&mut conn, |tx| mark_uploading(tx, command, 0)).unwrap();
                step(&mut conn, |tx| record_outcome(tx, command, 0, "busy")).unwrap();
            }
            assert_eq!(state_of(&conn, command, 0), "refused");
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::Refused
            );
        }

        // 4. All attachments outcome_unknown (zero accepted) -> caption refused.
        {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            drive_to_reference_ready(&mut conn, command, 0, 1_000);
            step(&mut conn, |tx| issue_permit(tx, command, 0, 1_100)).unwrap();
            step(&mut conn, |tx| record_commit(tx, command, 0)).unwrap();
            step(&mut conn, |tx| record_outcome(tx, command, 0, "failed")).unwrap();
            assert_eq!(state_of(&conn, command, 0), "outcome_unknown");
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::Refused
            );
        }
    }

    #[test]
    fn caption_crash_recovery_marks_in_flight_unknown_and_refuses_zero_accepted_pending() {
        let mut conn = ledger();
        let make = |conn: &mut Connection| {
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            command
        };
        let cmd_permit = make(&mut conn);
        let cmd_commit = make(&mut conn);
        let cmd_zero_accepted = make(&mut conn);
        let cmd_with_accepted = make(&mut conn);
        let cmd_uploading = make(&mut conn);

        conn.execute_batch(&format!(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id IN ('{cmd_permit}','{cmd_commit}','{cmd_with_accepted}');
             UPDATE rcs_media_caption_ledger SET state='permit_issued',permit_at_ms=10 WHERE command_id='{cmd_permit}';
             UPDATE rcs_media_caption_ledger SET state='committed',permit_at_ms=10 WHERE command_id='{cmd_commit}';
             UPDATE rcs_media_send_ledger SET state='committed' WHERE command_id='{cmd_zero_accepted}';
             UPDATE rcs_media_send_ledger SET state='uploading' WHERE command_id='{cmd_uploading}';"
        ))
        .unwrap();

        step(&mut conn, recover_interrupted).unwrap();

        assert_eq!(
            caption_row(&conn, cmd_permit).unwrap().unwrap().state,
            CaptionState::OutcomeUnknown
        );
        assert_eq!(
            caption_row(&conn, cmd_commit).unwrap().unwrap().state,
            CaptionState::OutcomeUnknown
        );
        assert_eq!(state_of(&conn, cmd_zero_accepted, 0), "outcome_unknown");
        assert_eq!(
            caption_row(&conn, cmd_zero_accepted)
                .unwrap()
                .unwrap()
                .state,
            CaptionState::Refused
        );
        assert_eq!(
            caption_row(&conn, cmd_with_accepted)
                .unwrap()
                .unwrap()
                .state,
            CaptionState::Pending
        );
        assert_eq!(state_of(&conn, cmd_uploading, 0), "pending");
        assert_eq!(
            caption_row(&conn, cmd_uploading).unwrap().unwrap().state,
            CaptionState::Pending
        );
    }

    #[test]
    fn caption_outcome_state_machine_handles_ok_refusals_failures_and_idempotency() {
        // Happy path: permit_issued -> committed -> accepted + confirmation timestamp.
        {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            conn.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            let tmp = step(&mut conn, |tx| {
                issue_caption_permit(tx, command, "g-conv", 5_000)
            })
            .unwrap();
            assert_eq!(caption_for_tmp_id(&conn, &tmp).unwrap(), Some(command));
            // ok before commit is rejected.
            assert_eq!(
                step(&mut conn, |tx| record_caption_outcome(
                    tx, command, "ok", 5_100
                )),
                Err(Error::InvalidRequest("RCS media caption outcome"))
            );
            step(&mut conn, |tx| record_caption_commit(tx, command)).unwrap();
            let report = step(&mut conn, |tx| {
                record_caption_outcome(tx, command, "ok", 5_200)
            })
            .unwrap();
            assert_eq!(
                report,
                CaptionOutcomeReport {
                    set_confirmation_at_ms: Some(5_000),
                    clear_confirmation: false,
                    emit_message_failed: false,
                }
            );
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::Accepted
            );
            // Duplicate ok is idempotent and does not rewrite confirmation.
            let dup = step(&mut conn, |tx| {
                record_caption_outcome(tx, command, "ok", 5_300)
            })
            .unwrap();
            assert_eq!(dup.set_confirmation_at_ms, None);
        }

        // Both pre- and post-commit definite refusals emit failure.
        for (code, committed) in [
            ("members_changed", false),
            ("rejected", false),
            ("members_changed", true),
            ("rejected", true),
        ] {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            conn.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            step(&mut conn, |tx| {
                issue_caption_permit(tx, command, "g-conv", 5_000)
            })
            .unwrap();
            if committed {
                step(&mut conn, |tx| record_caption_commit(tx, command)).unwrap();
            }
            let report = step(&mut conn, |tx| {
                record_caption_outcome(tx, command, code, 5_100)
            })
            .unwrap();
            assert!(report.clear_confirmation);
            assert!(report.emit_message_failed);
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::Refused
            );
        }

        // Committed + failure/timeout -> outcome_unknown without a confirmed failure.
        {
            let mut conn = ledger();
            let command = CommandId::new();
            let plan = plan_expansion("cap", &[AttachmentId::new()]).unwrap();
            step(&mut conn, |tx| {
                materialize_with_caption(tx, command, &plan, true)
            })
            .unwrap();
            conn.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            step(&mut conn, |tx| {
                issue_caption_permit(tx, command, "g-conv", 5_000)
            })
            .unwrap();
            step(&mut conn, |tx| record_caption_commit(tx, command)).unwrap();
            let report = step(&mut conn, |tx| {
                record_caption_outcome(tx, command, "timeout", 5_500)
            })
            .unwrap();
            assert!(report.clear_confirmation);
            assert!(!report.emit_message_failed);
            assert_eq!(
                caption_row(&conn, command).unwrap().unwrap().state,
                CaptionState::OutcomeUnknown
            );
        }
    }

    #[test]
    fn aggregate_status_waits_for_both_media_and_caption_and_handles_caption_failure() {
        let (_dir, client, device) = client();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();
        record_command(conn, command, message.record.message_id, device).unwrap();
        let tx = conn.transaction().unwrap();
        materialize_with_caption(
            &tx,
            command,
            &plan_expansion("cap", &[attachment]).unwrap(),
            true,
        )
        .unwrap();
        tx.execute(
            "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
        emit_rcs_media_state(&tx, &ctx, command, 0, RcsMediaSyncState::Sending, None).unwrap();
        issue_caption_permit(&tx, command, "g-conv", 1_000).unwrap();
        record_caption_commit(&tx, command).unwrap();
        set_meta(&tx, &caption_confirmation_key(command), "1000").unwrap();

        // Attachment Sent alone must NOT advance message aggregate to Sent while caption is unconfirmed.
        let (_, aggregate) = apply_echo_receipt(
            &tx,
            &ctx,
            command,
            0,
            message.record.message_id,
            RcsProjectedStatus::Sent,
        )
        .unwrap();
        assert_eq!(aggregate, None);

        // Caption Sent advances aggregate to Sent and clears caption confirmation marker.
        let (changed, aggregate) = apply_caption_echo_receipt(
            &tx,
            command,
            message.record.message_id,
            RcsProjectedStatus::Sent,
        )
        .unwrap();
        assert!(changed);
        assert_eq!(aggregate, Some(RcsMessageStatus::Sent));
        assert_eq!(
            get_meta(&tx, &caption_confirmation_key(command)).unwrap(),
            None
        );
        assert_eq!(
            caption_row(&tx, command).unwrap().unwrap().state,
            CaptionState::Accepted
        );

        // Attachment Delivered waits for caption Delivered.
        let (_, aggregate) = apply_echo_receipt(
            &tx,
            &ctx,
            command,
            0,
            message.record.message_id,
            RcsProjectedStatus::Delivered,
        )
        .unwrap();
        assert_eq!(aggregate, Some(RcsMessageStatus::Sent));

        // Caption Failed settles caption to outcome_unknown and returns Failed aggregate.
        let (changed, aggregate) = apply_caption_echo_receipt(
            &tx,
            command,
            message.record.message_id,
            RcsProjectedStatus::Failed,
        )
        .unwrap();
        assert!(changed);
        assert_eq!(aggregate, Some(RcsMessageStatus::Failed));
        assert_eq!(
            caption_row(&tx, command).unwrap().unwrap().state,
            CaptionState::OutcomeUnknown
        );

        // Attachment Read cannot advance aggregate while caption is failed.
        let (_, aggregate) = apply_echo_receipt(
            &tx,
            &ctx,
            command,
            0,
            message.record.message_id,
            RcsProjectedStatus::Read,
        )
        .unwrap();
        assert_eq!(aggregate, None);

        // Caption later Delivered recovers from failed and advances aggregate to Delivered.
        let (changed, aggregate) = apply_caption_echo_receipt(
            &tx,
            command,
            message.record.message_id,
            RcsProjectedStatus::Delivered,
        )
        .unwrap();
        assert!(changed);
        assert_eq!(aggregate, Some(RcsMessageStatus::Delivered));
        assert_eq!(
            caption_row(&tx, command).unwrap().unwrap().state,
            CaptionState::Accepted
        );
    }

    #[test]
    fn caption_confirmation_expiry_settles_to_outcome_unknown_without_failed_status() {
        let (_dir, client, device) = client();
        let config = client.lock().unwrap().config.clone();
        let profile = KeyProfile::new(config.vault_id.0, 1).unwrap();
        let passphrase = "correct horse battery staple";
        let root = derive_root_key(passphrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        let mut message = rcs_message(device, Direction::Outgoing);
        let attachment = AttachmentId::new();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        {
            let mut store = client.lock().unwrap();
            let tx = store.conn.transaction().unwrap();
            insert_message(&tx, &message).unwrap();
            record_command(&tx, command, message.record.message_id, device).unwrap();
            materialize_with_caption(
                &tx,
                command,
                &plan_expansion("cap", &[attachment]).unwrap(),
                true,
            )
            .unwrap();
            tx.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted',permit_at_ms=1000 WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            issue_caption_permit(&tx, command, "g-conv", 1_000).unwrap();
            record_caption_commit(&tx, command).unwrap();
            record_caption_outcome(&tx, command, "ok", 1_050).unwrap();
            set_meta(&tx, &caption_confirmation_key(command), "1000").unwrap();
            tx.commit().unwrap();
        }
        client.unlock(&profile, &header, passphrase).unwrap();
        assert_eq!(
            client.expire_rcs_media_confirmations_at(120_999).unwrap(),
            0
        );
        assert_eq!(
            client.expire_rcs_media_confirmations_at(121_000).unwrap(),
            1
        );
        assert_eq!(
            client.expire_rcs_media_confirmations_at(121_001).unwrap(),
            0
        );
        assert!(
            client
                .rcs_message_status(message.record.message_id)
                .unwrap()
                .is_none()
        );
        let store = client.lock().unwrap();
        assert_eq!(
            caption_row(&store.conn, command).unwrap().unwrap().state,
            CaptionState::OutcomeUnknown
        );
        assert_eq!(
            get_meta(&store.conn, &caption_confirmation_key(command)).unwrap(),
            None
        );
    }

    #[test]
    fn record_receive_manifest_upgrades_unheld_media_ref_keeps_metadata_and_enforces_gateway_conflict()
     {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let message_id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();

        let thumb = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "attachment.jpg".into(),
            plaintext_bytes: 249_864,
            too_large: false,
            media_ref: r#"{"media_id":"thumb-1","thumbnail_only":true,"action_message_id":"part"}"#
                .into(),
        };
        let full = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/png".into(),
            display_name: "IMG_001.png".into(),
            plaintext_bytes: 500_000,
            too_large: false,
            media_ref: r#"{"media_id":"full-1","action_message_id":"part"}"#.into(),
        };

        // 1. Initial manifest writes Downloading row and one checkpoint.
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&thumb),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let outbox_count = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(outbox_count(conn), 1);

        // 2. Exact match replay is a benign no-op (no duplicate checkpoint).
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&thumb),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(outbox_count(conn), 1);

        // 3. Different source gateway is always rejected with Error::Conflict.
        {
            let tx = conn.transaction().unwrap();
            assert_eq!(
                record_receive_manifest(
                    &tx,
                    message_id,
                    DeviceId::new(),
                    std::slice::from_ref(&thumb),
                    false,
                    &ctx,
                ),
                Err(Error::Conflict)
            );
        }

        // 4. The local descriptor upgrades; replicated placeholder metadata remains immutable.
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&full),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let tasks = pending_receive_tasks(conn, device).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].media_ref, full.media_ref);
        assert_eq!(tasks[0].media_type, "image/png");
        assert_eq!(tasks[0].display_name, "IMG_001.png");
        assert_eq!(tasks[0].plaintext_bytes, 500_000);
        let view = receive_view(conn, message_id, 0).unwrap().unwrap();
        assert_eq!(view.media_type, "image/jpeg");
        assert_eq!(view.display_name, "attachment.jpg");
        assert_eq!(view.plaintext_bytes, 249_864);
        assert_eq!(outbox_count(conn), 1, "downloading state did not change");

        // 5. Failed unheld slot resets to downloading and enqueues checkpoint when media_ref upgrades.
        {
            let tx = conn.transaction().unwrap();
            mark_receive_state(&tx, &ctx, device, message_id, 0, RcsMediaSyncState::Failed)
                .unwrap();
            tx.commit().unwrap();
        }
        let before_upgrade = outbox_count(conn);
        conn.execute(
            "UPDATE rcs_media_receive_local SET media_ref=?,media_type=? WHERE message_id=? AND attachment_index=0",
            params![thumb.media_ref.as_bytes(), thumb.media_type, message_id.to_string()],
        ).unwrap();
        let upgraded2 = RcsIncomingAttachment {
            media_ref: r#"{"media_id":"full-2","action_message_id":"part"}"#.into(),
            ..full.clone()
        };
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&upgraded2),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            receive_view(conn, message_id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::Downloading
        );
        assert_eq!(
            pending_receive_tasks(conn, device).unwrap()[0].media_ref,
            upgraded2.media_ref
        );
        assert_eq!(outbox_count(conn), before_upgrade + 1);

        // 6. Held slot (admission_token IS NOT NULL) is a benign no-op (does NOT overwrite media_ref).
        {
            let tx = conn.transaction().unwrap();
            assert!(matches!(
                admit_receive_download(&tx, device, message_id, 0, Some(u64::MAX)).unwrap(),
                ReceiveDownloadAdmission::Held { .. }
            ));
            let upgraded3 = RcsIncomingAttachment {
                media_ref: r#"{"media_id":"full-3"}"#.into(),
                ..full.clone()
            };
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&upgraded3),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            pending_receive_tasks(conn, device).unwrap()[0].media_ref,
            upgraded2.media_ref
        );

        // 7. Prepared slot refuses an otherwise eligible thumbnail-to-full upgrade.
        let prepared_id = AttachmentId::new();
        conn.execute(
            "UPDATE rcs_media_receive_local SET admission_token=NULL,prepared_attachment_id=?,media_ref=?,media_type=? WHERE message_id=? AND attachment_index=0",
            params![prepared_id.to_string(), thumb.media_ref.as_bytes(), thumb.media_type, message_id.to_string()],
        )
        .unwrap();
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&full),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            pending_receive_tasks(conn, device).unwrap()[0].media_ref,
            thumb.media_ref
        );

        // 8. Stored guard stands alone even without a prepared ID.
        conn.execute("UPDATE rcs_media_receive_local SET prepared_attachment_id=NULL WHERE message_id=? AND attachment_index=0", [message_id.to_string()]).unwrap();
        conn.execute(
            "UPDATE rcs_media_receive SET state='stored',attachment_id=? WHERE message_id=? AND attachment_index=0",
            params![prepared_id.to_string(), message_id.to_string()],
        )
        .unwrap();
        let before_stored = outbox_count(conn);
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&full),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(outbox_count(conn), before_stored);
        let local_ref: Vec<u8> = conn.query_row("SELECT media_ref FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=0", [message_id.to_string()], |row| row.get(0)).unwrap();
        assert_eq!(local_ref, thumb.media_ref.as_bytes());
    }

    #[test]
    fn record_receive_manifest_ignores_too_large_empty_ref_and_thumbnail_downgrade() {
        let (_dir, client, device) = client();
        let message = rcs_message(device, Direction::Incoming);
        let message_id = message.record.message_id;
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        insert_message(conn, &message).unwrap();

        let full = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "photo.jpg".into(),
            plaintext_bytes: 512_000,
            too_large: false,
            media_ref: r#"{"media_id":"full-1"}"#.into(),
        };
        let too_large_empty = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "photo.jpg".into(),
            plaintext_bytes: 512_000,
            too_large: true,
            media_ref: String::new(),
        };
        let thumb_only = RcsIncomingAttachment {
            original_index: 0,
            media_type: "image/jpeg".into(),
            display_name: "photo.jpg".into(),
            plaintext_bytes: 512_000,
            too_large: false,
            media_ref: r#"{"media_id":"thumb-1","thumbnail_only":true}"#.into(),
        };

        // Initial manifest records full-size media_ref.
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&full),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            pending_receive_tasks(conn, device).unwrap()[0].media_ref,
            full.media_ref
        );

        // 1. too_large replay with empty media_ref must NOT wipe existing media_ref.
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&too_large_empty),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            pending_receive_tasks(conn, device).unwrap()[0].media_ref,
            full.media_ref
        );

        // 2. thumbnail_only replay must NOT downgrade full-size media_ref.
        {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(&thumb_only),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            pending_receive_tasks(conn, device).unwrap()[0].media_ref,
            full.media_ref
        );

        // 3. Even when slot is Failed, neither too_large nor thumbnail_only wipes/downgrades or resets state.
        {
            let tx = conn.transaction().unwrap();
            mark_receive_state(&tx, &ctx, device, message_id, 0, RcsMediaSyncState::Failed)
                .unwrap();
            tx.commit().unwrap();
        }
        for replay in [&too_large_empty, &thumb_only] {
            let tx = conn.transaction().unwrap();
            record_receive_manifest(
                &tx,
                message_id,
                device,
                std::slice::from_ref(replay),
                false,
                &ctx,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            receive_view(conn, message_id, 0).unwrap().unwrap().state,
            RcsMediaSyncState::Failed
        );
        let stored_ref: Vec<u8> = conn
            .query_row(
                "SELECT media_ref FROM rcs_media_receive_local WHERE message_id=? AND attachment_index=0",
                [message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_ref, full.media_ref.as_bytes());
    }

    #[test]
    fn attachment_confirmation_expiry_refuses_pending_caption_when_no_live_accepted_remains() {
        let (_dir, client, device) = client();
        let config = client.lock().unwrap().config.clone();
        let profile = KeyProfile::new(config.vault_id.0, 1).unwrap();
        let passphrase = "open sesame for caption expiry";
        let root = derive_root_key(passphrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        let attachment = AttachmentId::new();
        let mut message = rcs_message(device, Direction::Outgoing);
        message.body = "waiting caption".into();
        message.record.attachments.push(AttachmentReference {
            attachment_id: attachment,
            pending: true,
        });
        let command = CommandId::new();
        {
            let mut store = client.lock().unwrap();
            let tx = store.conn.transaction().unwrap();
            insert_message(&tx, &message).unwrap();
            record_command(&tx, command, message.record.message_id, device).unwrap();
            materialize_with_caption(
                &tx,
                command,
                &plan_expansion("waiting caption", &[attachment]).unwrap(),
                true,
            )
            .unwrap();
            tx.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted',permit_at_ms=1000 WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO rcs_media_send_status(message_id,attachment_index,state,reason) VALUES(?,0,'sending',NULL)",
                [message.record.message_id.to_string()],
            )
            .unwrap();
            set_meta(&tx, &confirmation_key(command, 0), "1000").unwrap();
            tx.commit().unwrap();
        }
        client.unlock(&profile, &header, passphrase).unwrap();
        assert!(client.has_pending_rcs_media_caption(command).unwrap());

        assert_eq!(
            client.expire_rcs_media_confirmations_at(121_000).unwrap(),
            1
        );
        assert!(!client.has_pending_rcs_media_caption(command).unwrap());
        let store = client.lock().unwrap();
        assert_eq!(
            caption_row(&store.conn, command).unwrap().unwrap().state,
            CaptionState::Refused
        );
        let send_state: String = store
            .conn
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
                [message.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(send_state, "outcome_unknown");
    }

    #[test]
    fn reopen_backfills_only_legacy_captions_without_send_authority() {
        let (_dir, client, device) = client();
        let config = client.lock().unwrap().config.clone();
        let pending = CommandId::new();
        let permitted = CommandId::new();
        let mut attachment_tmp = String::new();
        {
            let mut store = client.lock().unwrap();
            let tx = store.conn.transaction().unwrap();
            for (command, has_permit) in [(pending, false), (permitted, true)] {
                let mut message = rcs_message(device, Direction::Outgoing);
                message.provider_message_id = Some(command.to_string());
                assert_eq!(insert_message(&tx, &message).unwrap(), Inserted::New);
                record_command(&tx, command, message.record.message_id, device).unwrap();
                tx.execute(
                    "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,1,'sim',?,0)",
                    params![command.to_string(), json(&message).unwrap()],
                )
                .unwrap();
                let plan = plan_expansion(&message.body, &[AttachmentId::new()]).unwrap();
                if !has_permit {
                    attachment_tmp = plan[0].tmp_id.clone();
                }
                materialize(&tx, command, &plan).unwrap();
                if has_permit {
                    tx.execute(
                        "UPDATE rcs_media_send_ledger SET state='accepted',permit_at_ms=1 WHERE command_id=?",
                        [command.to_string()],
                    )
                    .unwrap();
                }
            }
            tx.commit().unwrap();
        }
        drop(client);
        let reopened = Client::open(config.clone(), DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
        let caption_tmp = {
            let store = reopened.lock().unwrap();
            let caption = caption_row(&store.conn, pending).unwrap().unwrap();
            assert_eq!(caption.state, CaptionState::Pending);
            assert_ne!(caption.tmp_id, attachment_tmp);
            assert!(caption_row(&store.conn, permitted).unwrap().is_none());
            caption.tmp_id
        };
        drop(reopened);
        let reopened = Client::open(config, DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
        let store = reopened.lock().unwrap();
        assert_eq!(
            caption_row(&store.conn, pending).unwrap().unwrap().tmp_id,
            caption_tmp
        );
        assert!(caption_row(&store.conn, permitted).unwrap().is_none());
        assert!(!has_pending_caption(&store.conn, pending).unwrap());
        store
            .conn
            .execute(
                "UPDATE rcs_media_send_ledger SET state='accepted' WHERE command_id=?",
                [pending.to_string()],
            )
            .unwrap();
        assert!(has_pending_caption(&store.conn, pending).unwrap());
    }

    #[test]
    fn client_open_recovers_in_flight_captions_without_queuing_failed_status() {
        let (_dir, client, device) = client();
        let config = client.lock().unwrap().config.clone();
        let profile = KeyProfile::new(config.vault_id.0, 1).unwrap();
        let passphrase = "open sesame for reopen recovery";
        let root = derive_root_key(passphrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, passphrase).unwrap();

        let make_cmd = |client: &Client, caption_state: &str| -> (CommandId, MessageId) {
            let attachment = AttachmentId::new();
            let mut message = rcs_message(device, Direction::Outgoing);
            message.body = format!("caption-{caption_state}");
            message.provider_message_id = Some(format!("provider-{caption_state}"));
            message.record.attachments.push(AttachmentReference {
                attachment_id: attachment,
                pending: true,
            });
            let command = CommandId::new();
            let mut store = client.lock().unwrap();
            let tx = store.conn.transaction().unwrap();
            assert_eq!(insert_message(&tx, &message).unwrap(), Inserted::New);
            record_command(&tx, command, message.record.message_id, device).unwrap();
            materialize_with_caption(
                &tx,
                command,
                &plan_expansion(&message.body, &[attachment]).unwrap(),
                true,
            )
            .unwrap();
            tx.execute(
                "UPDATE rcs_media_send_ledger SET state='accepted',permit_at_ms=1000 WHERE command_id=?",
                [command.to_string()],
            )
            .unwrap();
            tx.execute(
                "UPDATE rcs_media_caption_ledger SET state=?,permit_at_ms=1000,google_conversation_id='g-conv' WHERE command_id=?",
                params![caption_state, command.to_string()],
            )
            .unwrap();
            set_meta(&tx, &caption_confirmation_key(command), "1000").unwrap();
            tx.commit().unwrap();
            (command, message.record.message_id)
        };

        let (cmd_permit, msg_permit) = make_cmd(&client, "permit_issued");
        let (cmd_commit, msg_commit) = make_cmd(&client, "committed");
        let outbox_before: i64 = {
            let store = client.lock().unwrap();
            store
                .conn
                .query_row("SELECT COALESCE(MAX(seq), 0) FROM outbox", [], |row| {
                    row.get(0)
                })
                .unwrap()
        };
        drop(client);

        let reopened = Client::open(config, DatabaseKey::new(&[11; 32]).unwrap()).unwrap();
        for (command, message_id) in [(cmd_permit, msg_permit), (cmd_commit, msg_commit)] {
            assert!(reopened.rcs_message_status(message_id).unwrap().is_none());

            let store = reopened.lock().unwrap();
            assert_eq!(
                caption_row(&store.conn, command).unwrap().unwrap().state,
                CaptionState::OutcomeUnknown
            );
            assert_eq!(
                get_meta(&store.conn, &caption_confirmation_key(command)).unwrap(),
                None
            );
        }
        let queued_failed: Vec<MessageId> = {
            let store = reopened.lock().unwrap();
            let mut stmt = store
                .conn
                .prepare("SELECT plain FROM outbox WHERE seq > ? ORDER BY seq")
                .unwrap();
            stmt.query_map([outbox_before], |row| row.get::<_, Vec<u8>>(0))
                .unwrap()
                .filter_map(|plain| {
                    let bytes = plain.expect("outbox row");
                    match serde_json::from_slice::<PrivatePayload>(&bytes).expect("outbox payload")
                    {
                        PrivatePayload::RcsMessageStatus {
                            message_id,
                            status: RcsMessageStatus::Failed,
                            ..
                        } => Some(message_id),
                        _ => None,
                    }
                })
                .collect()
        };
        assert!(!queued_failed.contains(&msg_permit));
        assert!(!queued_failed.contains(&msg_commit));
    }
}
