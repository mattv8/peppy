//! Durable local state for encrypted compose-draft synchronization.
//!
//! Transport owns retries; this module owns the stable revision bytes and all
//! local reconciliation decisions so a retry can never mint a different draft
//! revision.

use crate::{
    AttachmentId, AttachmentState, CipherObject, Client, CommandId, ComposeDraft, ConversationId,
    DraftId, DraftSendParts, Error, GatewayRoute, GroupDraftSend, LinkedGroupRefusal, MessageId,
    PurposeKey, Store, VaultId, attachment_retention, attachment_row, conversation_match, decode,
    media,
};
use peppy_crypto::{FileKey, decrypt, encrypt};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::fmt;
#[cfg(feature = "test-support")]
use std::sync::{Arc, Mutex, PoisonError};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub type ResurrectionTestHook = Arc<dyn Fn(DraftId) + Send + Sync>;
/// Hooks keyed by the draft they pause, so a hook installed by one test client
/// never fires for another client's draft in the same process.
#[cfg(feature = "test-support")]
static RESURRECTION_TEST_HOOKS: Mutex<Vec<(DraftId, ResurrectionTestHook)>> =
    Mutex::new(Vec::new());

/// Removes the hook installed for one draft when dropped, including on unwind.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub struct ResurrectionTestHookGuard {
    draft_id: DraftId,
}

#[cfg(feature = "test-support")]
impl Drop for ResurrectionTestHookGuard {
    fn drop(&mut self) {
        let mut hooks = RESURRECTION_TEST_HOOKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hooks.retain(|(draft_id, _)| *draft_id != self.draft_id);
    }
}

#[derive(Serialize, Deserialize)]
struct SendIntentSnapshot {
    conversation_id: ConversationId,
    text: String,
    recipients: Vec<String>,
    attachment_ids: Vec<AttachmentId>,
    route: Option<GatewayRoute>,
    #[serde(default)]
    parts: Option<DraftSendParts>,
    /// Group fields of a send to two or more recipients; absent for 1:1 intents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<GroupDraftSend>,
    /// Local id of the replied-to message; absent for a send that is not a reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<MessageId>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecordAttachmentV1 {
    pub attachment_id: AttachmentId,
    pub media_type: String,
    pub display_name: String,
    pub plaintext_bytes: u64,
    pub ciphertext_bytes: u64,
    pub ciphertext_sha256: String,
    pub stream_version: u32,
    pub file_key: Vec<u8>,
}

impl fmt::Debug for DraftRecordAttachmentV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DraftRecordAttachmentV1")
            .field("attachment_id", &self.attachment_id)
            .field("media_type", &self.media_type)
            .field("plaintext_bytes", &self.plaintext_bytes)
            .field("ciphertext_bytes", &self.ciphertext_bytes)
            .field("stream_version", &self.stream_version)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecordV1 {
    pub version: u8,
    pub draft_id: DraftId,
    pub revision_id: Uuid,
    pub text: String,
    pub recipients: Vec<String>,
    pub route: Option<GatewayRoute>,
    pub attachments: Vec<DraftRecordAttachmentV1>,
    pub authored_at_ms: i64,
    /// Group name of a draft to two or more members; serialized only when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
}

impl fmt::Debug for DraftRecordV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DraftRecordV1")
            .field("version", &self.version)
            .field("draft_id", &self.draft_id)
            .field("revision_id", &self.revision_id)
            .field("attachment_count", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftPush {
    pub draft_id: DraftId,
    pub revision_id: Uuid,
    pub base_revision_id: Option<Uuid>,
    pub sealed_record: Vec<u8>,
    pub attachment_ids: Vec<AttachmentId>,
    pub authored: bool,
    pub resolves_branch_ids: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftReviewCandidate {
    pub draft_id: DraftId,
    pub branch_id: Uuid,
    pub revision_id: Uuid,
    pub scan_fence: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftUpload {
    pub object: CipherObject,
    pub draft_id: DraftId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftTerminalReasonCore {
    Sent,
    Discarded,
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftPushOutcome {
    Accepted {
        branch_id: Uuid,
        expires_at_ms: i64,
        conflict: bool,
    },
    Terminated(DraftTerminalReasonCore),
    BranchLimit,
    AttachmentUnavailable,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteDraftChange {
    Head {
        draft_id: DraftId,
        branch_id: Uuid,
        revision_id: Uuid,
        parent_revision_id: Option<Uuid>,
        sealed_record: Vec<u8>,
        attachment_ids: Vec<AttachmentId>,
        expires_at_ms: i64,
    },
    BranchClosed {
        draft_id: DraftId,
        branch_id: Uuid,
    },
    Terminal {
        draft_id: DraftId,
        reason: DraftTerminalReasonCore,
        command_id: Option<CommandId>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDraftSend {
    pub draft_id: DraftId,
    pub revision_id: Uuid,
    pub command_id: CommandId,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftSendPush {
    Ready(DraftPush),
    NotPending,
    MediaPending,
    Paused,
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraftApplySummary {
    pub own_echoes: usize,
    pub stale_own_heads: usize,
    pub adopted: usize,
    pub merged: usize,
    pub conflicts: usize,
    pub branches_closed: usize,
    pub terminals: usize,
    pub quarantined: usize,
    pub recovered_sends: usize,
    pub recovery_error: Option<Error>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftSendGate {
    pub remote: Option<RemoteDraftSend>,
    pub reused_intent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftSyncState {
    LocalOnly,
    SavedLocal,
    Syncing,
    Synced,
    Paused,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftNotice {
    RestoredAfterExpiry,
    KeptAfterSent,
    UpdatedFromOtherDevice,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftConflictVersion {
    pub branch_id: Uuid,
    pub text: String,
    pub attachment_ids: Vec<AttachmentId>,
    pub recipient_ids: Vec<String>,
    pub route: Option<GatewayRoute>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftSyncStatus {
    pub state: DraftSyncState,
    pub expires_at_ms: Option<i64>,
    pub conflicts: Vec<DraftConflictVersion>,
    pub notice: Option<DraftNotice>,
    pub send_requires_connection: bool,
}
/// Transfer and local-availability state of an attachment referenced by a compose draft.
/// This is independent of the draft's local save and remote synchronization acknowledgements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftAttachmentState {
    Saving,
    Local,
    Waiting,
    Uploading,
    Uploaded,
    UploadFailed,
    Downloading,
    DownloadFailed,
    Unavailable,
}
/// Direction of a host-reported transfer failure for a draft attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftTransferDirection {
    Upload,
    Download,
}
type PendingPushRow = (
    String,
    String,
    Option<String>,
    Vec<u8>,
    i64,
    String,
    Option<String>,
);
type AttachmentDescriptorRow = (String, String, i64, i64, String, i64, Vec<u8>);
type PendingEligibilityRow = (String, Option<String>, Option<Vec<u8>>, i64, i64);

fn review_scan_fence(conn: &Connection, draft_id: DraftId) -> Result<String, Error> {
    use sha2::{Digest, Sha256};

    fn frame(hash: &mut Sha256, bytes: &[u8]) {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }

    let mut hash = Sha256::new();
    let cursor: String =
        conn.query_row("SELECT cursor FROM draft_sync_meta WHERE id=1", [], |row| {
            row.get(0)
        })?;
    frame(&mut hash, cursor.as_bytes());
    let mut statement = conn.prepare(
        "SELECT kind, branch, identity, record FROM (
            SELECT 'conflict' AS kind, branch_id AS branch, remote_draft_id AS identity, record FROM draft_sync_conflicts WHERE draft_id=?1
            UNION ALL SELECT 'deferred', branch_id, revision_id, record FROM draft_deferred_heads WHERE draft_id=?1
            UNION ALL SELECT 'fallback', branch_id, '', record FROM draft_sync_merge_fallbacks WHERE draft_id=?1
            UNION ALL SELECT 'barrier', '', '', X'' FROM draft_legacy_review_barriers WHERE draft_id=?1
         ) ORDER BY kind, branch, identity, record",
    )?;
    let rows = statement.query_map([draft_id.to_string()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Vec<u8>>(3)?,
        ))
    })?;
    for row in rows {
        let (kind, branch, identity, record) = row?;
        for value in [
            kind.as_bytes(),
            branch.as_bytes(),
            identity.as_bytes(),
            &record,
        ] {
            frame(&mut hash, value);
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn initialize_review_evidence(conn: &Connection) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    let initialized: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='draft_legacy_review_barriers')",
        [],
        |row| row.get(0),
    )?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS draft_deferred_heads(draft_id TEXT NOT NULL, branch_id TEXT NOT NULL, revision_id TEXT NOT NULL, record BLOB NOT NULL, PRIMARY KEY(draft_id,branch_id));
         CREATE TABLE IF NOT EXISTS draft_review_scan_proofs(draft_id TEXT PRIMARY KEY, branch_id TEXT NOT NULL, revision_id TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS draft_legacy_review_barriers(draft_id TEXT PRIMARY KEY);",
    )?;
    if !initialized {
        tx.execute_batch(
            "INSERT OR IGNORE INTO draft_legacy_review_barriers(draft_id)
             SELECT f.draft_id FROM draft_sync_merge_fallbacks f JOIN draft_sync d ON d.draft_id=f.draft_id
             WHERE d.branch_id IS NULL AND d.state!='retired' AND d.discard_pending=0;
             UPDATE draft_sync SET state='review_pending' WHERE draft_id IN (SELECT draft_id FROM draft_legacy_review_barriers);",
        )?;
    }
    tx.commit()?;
    Ok(())
}
type OwnHeadRow = (
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    Option<Vec<u8>>,
    bool,
    bool,
);

impl Client {
    pub fn draft_terminal_reason(
        &self,
        draft_id: DraftId,
    ) -> Result<Option<DraftTerminalReasonCore>, Error> {
        let store = self.lock()?;
        let reason: Option<String> = store
            .conn
            .query_row(
                "SELECT reason FROM draft_sync_terminals WHERE draft_id=?",
                [draft_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        reason
            .map(|reason| match reason.as_str() {
                "sent" => Ok(DraftTerminalReasonCore::Sent),
                "discarded" => Ok(DraftTerminalReasonCore::Discarded),
                "expired" => Ok(DraftTerminalReasonCore::Expired),
                _ => Err(Error::Database),
            })
            .transpose()
    }

    pub fn draft_conflict_review_pending(&self, draft_id: DraftId) -> Result<bool, Error> {
        self.lock()?.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND state='review_pending')",
            [draft_id.to_string()],
            |row| row.get(0),
        ).map_err(Into::into)
    }

    pub fn draft_send_review_required(&self, draft_id: DraftId) -> Result<bool, Error> {
        draft_send_review_required(&self.lock()?.conn, draft_id)
    }

    pub fn draft_review_scan_candidates(&self) -> Result<Vec<DraftReviewCandidate>, Error> {
        let store = self.lock()?;
        let rows: Vec<(String, String, String)> = store.conn.prepare(
            "SELECT draft_id,branch_id,accepted_revision_id FROM draft_sync WHERE state='review_pending' AND branch_id IS NOT NULL AND accepted_revision_id IS NOT NULL AND branch_closed=0 AND pending_revision_id IS NULL AND authored_dirty=0 AND discard_pending=0"
        )?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(|(draft, branch, revision)| {
                Ok(DraftReviewCandidate {
                    draft_id: DraftId(parse_uuid(&draft)?),
                    branch_id: parse_uuid(&branch)?,
                    revision_id: parse_uuid(&revision)?,
                    scan_fence: review_scan_fence(&store.conn, DraftId(parse_uuid(&draft)?))?,
                })
            })
            .collect()
    }

    /// Called only after a complete, successful traversal of the hosted feed from zero.
    pub fn finish_draft_review_scan(
        &self,
        candidates: &[DraftReviewCandidate],
        heads: Vec<RemoteDraftChange>,
    ) -> Result<(), Error> {
        let mut store = self.lock()?;
        let mut verified = Vec::new();
        for change in heads {
            let draft_id = match &change {
                RemoteDraftChange::Head { draft_id, .. }
                | RemoteDraftChange::BranchClosed { draft_id, .. }
                | RemoteDraftChange::Terminal { draft_id, .. } => *draft_id,
            };
            if !candidates
                .iter()
                .any(|candidate| candidate.draft_id == draft_id)
            {
                continue;
            }
            let record = match &change {
                RemoteDraftChange::Head {
                    revision_id,
                    sealed_record,
                    attachment_ids,
                    ..
                } => {
                    let record = open_record(&store, draft_id, *revision_id, sealed_record)?;
                    if record_attachment_ids(&record) != *attachment_ids {
                        return Err(Error::Crypto);
                    }
                    Some(record)
                }
                _ => None,
            };
            verified.push((change, record));
        }
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for candidate in candidates {
            let exact: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND branch_id=? AND accepted_revision_id=? AND state='review_pending' AND branch_closed=0 AND pending_revision_id IS NULL AND authored_dirty=0 AND discard_pending=0)",
                params![candidate.draft_id.to_string(), candidate.branch_id.to_string(), candidate.revision_id.to_string()], |r| r.get(0)
            )?;
            if !exact || review_scan_fence(&tx, candidate.draft_id)? != candidate.scan_fence {
                continue;
            }
            let mut live = std::collections::BTreeMap::new();
            let mut terminal = false;
            for (change, record) in &verified {
                match change {
                    RemoteDraftChange::Head {
                        draft_id,
                        branch_id,
                        ..
                    } if *draft_id == candidate.draft_id => {
                        live.insert(*branch_id, record.as_ref().ok_or(Error::Database)?);
                    }
                    RemoteDraftChange::BranchClosed {
                        draft_id,
                        branch_id,
                    } if *draft_id == candidate.draft_id => {
                        live.remove(branch_id);
                    }
                    RemoteDraftChange::Terminal { draft_id, .. }
                        if *draft_id == candidate.draft_id =>
                    {
                        terminal = true;
                        live.clear();
                    }
                    _ => {}
                }
            }
            if terminal
                || !live
                    .get(&candidate.branch_id)
                    .is_some_and(|record| record.revision_id == candidate.revision_id)
            {
                continue;
            }
            let mut updates = Vec::new();
            let mut uncertain = false;
            for (branch, record) in &live {
                if *branch == candidate.branch_id {
                    continue;
                }
                let existing: Option<(String, Vec<u8>)> = tx
                    .query_row(
                        "SELECT remote_draft_id,record FROM draft_sync_conflicts WHERE draft_id=? AND branch_id=?",
                        params![candidate.draft_id.to_string(), branch.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((remote_id, existing)) = existing {
                    let existing: DraftRecordV1 =
                        serde_json::from_slice(&existing).map_err(|_| Error::Database)?;
                    if remote_id != candidate.draft_id.to_string()
                        || existing.draft_id != candidate.draft_id
                    {
                        uncertain = true;
                        break;
                    }
                    if existing == **record {
                        continue;
                    }
                }
                updates.push((*branch, *record));
            }
            if uncertain {
                continue;
            }
            install_remote_attachments(&tx, live[&candidate.branch_id])?;
            for (branch, record) in updates {
                install_remote_attachments(&tx, record)?;
                store_conflict(&tx, candidate.draft_id, branch, record)?;
            }
            clear_deferred_heads(&tx, candidate.draft_id)?;
            tx.execute(
                "DELETE FROM draft_legacy_review_barriers WHERE draft_id=?",
                [candidate.draft_id.to_string()],
            )?;
            if !fallback_is_tracked_base(&tx, candidate.draft_id)? {
                tx.execute(
                    "DELETE FROM draft_sync_merge_fallbacks WHERE draft_id=?",
                    [candidate.draft_id.to_string()],
                )?;
                remove_media_references(&tx, "fallback", &candidate.draft_id.to_string())?;
            }
            tx.execute("UPDATE draft_sync SET state=CASE WHEN (SELECT supported FROM draft_sync_meta WHERE id=1)=0 THEN 'paused' ELSE 'synced' END WHERE draft_id=? AND state='review_pending'", [candidate.draft_id.to_string()])?;
            tx.execute("INSERT INTO draft_review_scan_proofs(draft_id,branch_id,revision_id) VALUES(?,?,?) ON CONFLICT(draft_id) DO UPDATE SET branch_id=excluded.branch_id,revision_id=excluded.revision_id",
                params![candidate.draft_id.to_string(), candidate.branch_id.to_string(), candidate.revision_id.to_string()])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_draft_sync_supported(&self, supported: bool) -> Result<(), Error> {
        let store = self.lock()?;
        store.conn.execute(
            "UPDATE draft_sync_meta SET supported=? WHERE id=1",
            [i64::from(supported)],
        )?;
        if supported {
            store.conn.execute(
                "UPDATE draft_sync SET state='syncing' WHERE state='paused' AND pending_revision_id IS NOT NULL",
                [],
            )?;
        } else {
            store.conn.execute(
                "UPDATE draft_sync SET state='paused' WHERE state IN ('saved_local','syncing','synced','failed')",
                [],
            )?;
        }
        drop(store);
        let mut recovered = 0;
        self.recover_terminal_send_intents(&mut recovered)?;
        Ok(())
    }

    pub fn draft_sync_cursor(&self) -> Result<String, Error> {
        let store = self.lock()?;
        store
            .conn
            .query_row("SELECT cursor FROM draft_sync_meta WHERE id=1", [], |row| {
                row.get(0)
            })
            .map_err(Into::into)
    }

    /// An interrupted bootstrap must restart at cursor zero; incremental pages never prove a full scan.
    pub fn draft_bootstrap_required(&self) -> Result<bool, Error> {
        let store = self.lock()?;
        let complete: i64 = store.conn.query_row(
            "SELECT bootstrap_complete FROM draft_sync_meta WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        Ok(complete == 0)
    }

    pub fn pending_draft_uploads(&self) -> Result<Vec<DraftUpload>, Error> {
        let store = self.lock()?;
        let ids: Vec<(String, String)> = store.conn.prepare(
            "SELECT DISTINCT a.attachment_id, d.draft_id FROM attachments a JOIN compose_drafts c ON instr(c.attachment_ids,a.attachment_id)>0 JOIN draft_sync d ON d.draft_id=c.draft_id WHERE a.state='pending_upload' AND d.state NOT IN ('local_only','paused') AND (d.state!='review_pending' OR (SELECT supported FROM draft_sync_meta WHERE id=1)=1) AND NOT EXISTS(SELECT 1 FROM draft_sync_resurrection_attachments r WHERE r.new_attachment_id=a.attachment_id AND r.available=0)"
        )?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        ids.into_iter()
            .map(|(attachment, draft)| {
                let attachment_id = AttachmentId(parse_uuid(&attachment)?);
                let draft_id = DraftId(parse_uuid(&draft)?);
                let row = attachment_row(&store.conn, attachment_id)?.ok_or(Error::Database)?;
                Ok(DraftUpload {
                    draft_id,
                    object: CipherObject {
                        attachment_id,
                        ciphertext_bytes: row.ciphertext_bytes,
                        ciphertext_sha256: row.ciphertext_sha256,
                        remote_object_id: row.remote_object_id,
                    },
                })
            })
            .collect()
    }

    /// Pushes are gated only on this device's own uploads still pending. Remote-origin
    /// attachments are already stored by the server, so they never hold a push back.
    pub fn pending_draft_pushes(&self) -> Result<Vec<DraftPush>, Error> {
        let store = self.lock()?;
        Self::pending_pushes(&store.conn, None)
    }

    pub fn pending_draft_push_for(
        &self,
        draft_id: DraftId,
        expected_revision: Option<u64>,
    ) -> Result<DraftSendPush, Error> {
        let store = self.lock()?;
        let draft = crate::load_compose_draft(&store.conn, "draft_id", &draft_id.to_string())?
            .ok_or(Error::NotFound)?;
        if expected_revision.is_some_and(|revision| revision != draft.revision) {
            return Err(Error::StaleDraft {
                current_revision: draft.revision,
            });
        }
        let sync: Option<PendingEligibilityRow> = store.conn.query_row(
            "SELECT state,pending_revision_id,pending_sealed_record,discard_pending,authored_dirty FROM draft_sync WHERE draft_id=?",
            [draft_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).optional()?;
        let Some((state, revision, sealed, discard, dirty)) = sync else {
            return Ok(DraftSendPush::NotPending);
        };
        if state == "paused" {
            return Ok(DraftSendPush::Paused);
        }
        if state == "review_pending"
            && !store.conn.query_row(
                "SELECT supported FROM draft_sync_meta WHERE id=1",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(DraftSendPush::Paused);
        }
        if state == "local_only" || state == "retired" {
            return Ok(DraftSendPush::Unavailable);
        }
        if discard != 0 || (revision.is_none() && dirty == 0) {
            return Ok(DraftSendPush::NotPending);
        }
        for id in &draft.attachment_ids {
            if attachment_state(&store, *id, true)? == DraftAttachmentState::Unavailable {
                return Ok(DraftSendPush::Unavailable);
            }
            let row = attachment_row(&store.conn, *id)?;
            match row {
                None => return Ok(DraftSendPush::MediaPending),
                Some(row) if row.state == AttachmentState::PendingUpload => {
                    return Ok(DraftSendPush::MediaPending);
                }
                _ => {}
            }
        }
        if revision.is_none() || sealed.is_none() || discard != 0 {
            return Ok(DraftSendPush::NotPending);
        }
        Ok(Self::pending_pushes(&store.conn, Some(draft_id))?
            .into_iter()
            .next()
            .map(DraftSendPush::Ready)
            .unwrap_or(DraftSendPush::Unavailable))
    }

    fn pending_pushes(
        conn: &Connection,
        draft_id: Option<DraftId>,
    ) -> Result<Vec<DraftPush>, Error> {
        let filter = if draft_id.is_some() {
            " AND d.draft_id=?1"
        } else {
            ""
        };
        let query = format!(
            "SELECT d.draft_id,d.pending_revision_id,d.accepted_revision_id,d.pending_sealed_record,d.authored_dirty,c.attachment_ids,d.resolves_json FROM draft_sync d JOIN compose_drafts c ON c.draft_id=d.draft_id WHERE d.pending_revision_id IS NOT NULL AND d.pending_sealed_record IS NOT NULL AND d.state NOT IN ('paused','local_only') AND (d.state!='review_pending' OR (SELECT supported FROM draft_sync_meta WHERE id=1)=1) AND d.discard_pending=0 AND NOT EXISTS(SELECT 1 FROM json_each(c.attachment_ids) ids JOIN attachments a ON a.attachment_id=ids.value WHERE a.state='pending_upload'){filter}"
        );
        let params = draft_id.map(|id| id.to_string()).into_iter();
        let rows: Vec<PendingPushRow> = conn
            .prepare(&query)?
            .query_map(rusqlite::params_from_iter(params), |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(
                |(draft, revision, base, sealed_record, authored, attachments, resolves)| {
                    Ok(DraftPush {
                        draft_id: DraftId(parse_uuid(&draft)?),
                        revision_id: parse_uuid(&revision)?,
                        base_revision_id: parse_optional_uuid(base)?,
                        sealed_record,
                        attachment_ids: serde_json::from_str(&attachments)
                            .map_err(|_| Error::Database)?,
                        authored: authored != 0,
                        resolves_branch_ids: resolves
                            .map(|json| {
                                serde_json::from_str::<Vec<Uuid>>(&json)
                                    .map_err(|_| Error::Database)
                            })
                            .transpose()?
                            .unwrap_or_default(),
                    })
                },
            )
            .collect()
    }

    /// Records a PUT attempt before transport. An ACK can be lost after the server accepts it,
    /// so this evidence must outlive the pending snapshot and support negotiation.
    pub fn mark_draft_push_attempt(
        &self,
        draft_id: DraftId,
        revision_id: Uuid,
    ) -> Result<bool, Error> {
        let mut store = self.lock()?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let eligible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND pending_revision_id=? AND pending_sealed_record IS NOT NULL AND state NOT IN ('retired', 'local_only') AND discard_pending=0)",
            params![draft_id.to_string(), revision_id.to_string()],
            |row| row.get(0),
        )?;
        if eligible {
            tx.execute(
                "INSERT OR IGNORE INTO draft_push_attempts(draft_id,revision_id) VALUES(?,?)",
                params![draft_id.to_string(), revision_id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(eligible)
    }

    pub fn record_draft_push(
        &self,
        draft_id: DraftId,
        revision_id: Uuid,
        outcome: DraftPushOutcome,
    ) -> Result<(), Error> {
        self.record_draft_push_inner(draft_id, revision_id, outcome, None)
    }

    pub fn record_draft_push_receipt(
        &self,
        draft_id: DraftId,
        revision_id: Uuid,
        outcome: DraftPushOutcome,
        base_revision_id: Option<Uuid>,
        duplicate: bool,
    ) -> Result<(), Error> {
        self.record_draft_push_inner(
            draft_id,
            revision_id,
            outcome,
            Some((base_revision_id, duplicate)),
        )
    }

    fn record_draft_push_inner(
        &self,
        draft_id: DraftId,
        revision_id: Uuid,
        outcome: DraftPushOutcome,
        receipt: Option<(Option<Uuid>, bool)>,
    ) -> Result<(), Error> {
        if let DraftPushOutcome::Terminated(reason) = outcome {
            let summary = self.apply_draft_changes_inner(
                vec![RemoteDraftChange::Terminal {
                    draft_id,
                    reason,
                    command_id: None,
                }],
                None,
            )?;
            return summary.recovery_error.map_or(Ok(()), Err);
        }
        let store = self.lock()?;
        let live: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM draft_sync d WHERE d.draft_id=? AND d.state!='retired' AND d.discard_pending=0 AND NOT EXISTS(SELECT 1 FROM draft_sync_terminals t WHERE t.draft_id=d.draft_id))",
            [draft_id.to_string()],
            |row| row.get(0),
        )?;
        if !live {
            return Ok(());
        }
        match outcome {
            DraftPushOutcome::Accepted {
                branch_id,
                expires_at_ms,
                conflict,
            } => {
                let tx = store.conn.unchecked_transaction()?;
                let local_revision: i64 = tx.query_row(
                    "SELECT local_revision FROM draft_sync_revisions WHERE draft_id=? AND revision_id=?",
                    params![draft_id.to_string(), revision_id.to_string()],
                    |row| row.get(0),
                ).optional()?.ok_or(Error::Database)?;
                let stale: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=?1 AND accepted_revision_id IS NOT ?2 AND (accepted_local_revision>?3 OR (accepted_local_revision=?3 AND pending_revision_id IS NOT ?2)))",
                    params![draft_id.to_string(), revision_id.to_string(), local_revision],
                    |row| row.get(0),
                )?;
                if stale {
                    return Ok(());
                }
                if !conflict
                    && let Some((Some(base), false)) = receipt
                    && base != revision_id
                {
                    retire_direct_successor_intent(&tx, draft_id, branch_id, base, revision_id)?;
                }
                let reconciled_duplicate: bool = if receipt.is_some_and(|(_, duplicate)| duplicate)
                {
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM draft_review_scan_proofs WHERE draft_id=? AND branch_id=? AND revision_id=?)",
                        params![draft_id.to_string(), branch_id.to_string(), revision_id.to_string()], |r| r.get(0))?
                } else {
                    false
                };
                let deferred_other: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_deferred_heads WHERE draft_id=? AND branch_id!=?)",
                    params![draft_id.to_string(), branch_id.to_string()], |r| r.get(0)
                )?;
                let legacy_deferred_other: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_sync_merge_fallbacks f JOIN draft_sync d ON d.draft_id=f.draft_id WHERE f.draft_id=? AND d.branch_id IS NULL AND f.branch_id!=?)",
                    params![draft_id.to_string(), branch_id.to_string()], |r| r.get(0)
                )?;
                if (conflict && !reconciled_duplicate) || deferred_other || legacy_deferred_other {
                    promote_deferred_heads(&tx, draft_id, branch_id)?;
                    promote_distinct_fallback(&tx, draft_id, branch_id)?;
                    tx.execute(
                        "UPDATE draft_sync SET state=CASE WHEN EXISTS(SELECT 1 FROM draft_legacy_review_barriers WHERE draft_id=?1) THEN 'review_pending' WHEN EXISTS(SELECT 1 FROM draft_sync_conflicts WHERE draft_id=?1 AND remote_draft_id=?1) THEN CASE WHEN state='review_pending' THEN CASE WHEN (SELECT supported FROM draft_sync_meta WHERE id=1)=0 THEN 'paused' WHEN pending_revision_id IS NULL THEN 'synced' ELSE 'syncing' END ELSE state END ELSE 'review_pending' END WHERE draft_id=?1",
                        [draft_id.to_string()],
                    )?;
                } else {
                    remove_deferred_head(&tx, draft_id, branch_id)?;
                }
                let already: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND accepted_revision_id=?)",
                    params![draft_id.to_string(), revision_id.to_string()],
                    |row| row.get(0),
                )?;
                if already {
                    tx.commit()?;
                    return Ok(());
                }
                let pending: Option<Vec<u8>> = tx.query_row(
                    "SELECT pending_sealed_record FROM draft_sync WHERE draft_id=? AND pending_revision_id=?",
                    params![draft_id.to_string(), revision_id.to_string()],
                    |row| row.get(0),
                ).optional()?;
                if let Some(sealed) = pending {
                    let record = open_record(&store, draft_id, revision_id, &sealed)?;
                    store_merge_base(&tx, &record)?;
                } else {
                    clear_merge_state(&tx, draft_id)?;
                }
                acknowledge_revision(
                    &tx,
                    draft_id,
                    revision_id,
                    local_revision,
                    branch_id,
                    expires_at_ms,
                )?;
                tx.commit()?;
            }
            DraftPushOutcome::Terminated(_) => {
                unreachable!("handled before acquiring the store lock")
            }
            DraftPushOutcome::BranchLimit | DraftPushOutcome::Rejected => {
                let tx = store.conn.unchecked_transaction()?;
                let changed = tx.execute(
                    "UPDATE draft_sync SET state=CASE WHEN state='review_pending' THEN state ELSE 'failed' END WHERE draft_id=? AND pending_revision_id=? AND state!='retired'",
                    params![draft_id.to_string(), revision_id.to_string()],
                )?;
                let review_pending: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND state='review_pending')",
                    [draft_id.to_string()],
                    |row| row.get(0),
                )?;
                if changed != 0 && !review_pending && fallback_is_tracked_base(&tx, draft_id)? {
                    promote_merge_fallback(&tx, draft_id)?;
                }
                tx.commit()?;
            }
            DraftPushOutcome::AttachmentUnavailable => {
                store.conn.execute(
                    "UPDATE draft_sync SET state=CASE WHEN state='review_pending' THEN state ELSE 'failed' END WHERE draft_id=? AND pending_revision_id=? AND state!='retired'",
                    params![draft_id.to_string(), revision_id.to_string()],
                )?;
            }
        }
        Ok(())
    }

    pub fn pending_draft_discards(&self) -> Result<Vec<DraftId>, Error> {
        let store = self.lock()?;
        store
            .conn
            .prepare("SELECT draft_id FROM draft_sync WHERE discard_pending=1")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|r| Ok(DraftId(parse_uuid(&r?)?)))
            .collect()
    }

    pub fn draft_discard_pending(&self, draft_id: DraftId) -> Result<bool, Error> {
        self.lock()?
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND discard_pending=1)",
                [draft_id.to_string()],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    pub fn record_draft_discard(&self, draft_id: DraftId) -> Result<(), Error> {
        self.lock()?.conn.execute(
            "UPDATE draft_sync SET discard_pending=0 WHERE draft_id=?",
            [draft_id.to_string()],
        )?;
        Ok(())
    }

    pub fn apply_draft_changes(
        &self,
        changes: Vec<RemoteDraftChange>,
        next_after: &str,
    ) -> Result<(), Error> {
        let summary = self.apply_draft_changes_with_summary(changes, next_after)?;
        if let Some(error) = summary.recovery_error {
            return Err(error);
        }
        Ok(())
    }

    pub fn apply_draft_changes_with_summary(
        &self,
        changes: Vec<RemoteDraftChange>,
        next_after: &str,
    ) -> Result<DraftApplySummary, Error> {
        self.apply_draft_changes_inner(changes, Some(next_after))
    }

    fn apply_draft_changes_inner(
        &self,
        changes: Vec<RemoteDraftChange>,
        next_after: Option<&str>,
    ) -> Result<DraftApplySummary, Error> {
        let mut summary = DraftApplySummary::default();
        if next_after.is_some_and(|cursor| !canonical_cursor(cursor)) {
            return Err(Error::InvalidCursor);
        }
        let records = {
            let store = self.lock()?;
            changes
                .iter()
                .map(|change| match change {
                    RemoteDraftChange::Head {
                        draft_id,
                        revision_id,
                        sealed_record,
                        ..
                    } => {
                        let terminal: bool = store.conn.query_row(
                            "SELECT EXISTS(SELECT 1 FROM draft_sync_terminals WHERE draft_id=?)",
                            [draft_id.to_string()],
                            |row| row.get(0),
                        )?;
                        if terminal {
                            return Ok(None);
                        }
                        match open_record(&store, *draft_id, *revision_id, sealed_record) {
                            Ok(record) => Ok(Some(record)),
                            // A malformed or unauthentic record can never become valid on retry.
                            // Preserve only opaque identities and let unrelated records progress.
                            Err(Error::Crypto) => Ok(None),
                            // Historical keys may arrive after this page; do not advance the cursor.
                            Err(error) => Err(error),
                        }
                    }
                    _ => Ok(None),
                })
                .collect::<Result<Vec<Option<DraftRecordV1>>, Error>>()?
        };
        for draft_id in changes.iter().filter_map(|change| match change {
            RemoteDraftChange::Terminal {
                draft_id,
                reason: DraftTerminalReasonCore::Expired,
                ..
            } => Some(*draft_id),
            _ => None,
        }) {
            self.resurrect_expired_draft(draft_id)?;
        }
        let mut store = self.lock()?;
        let merge_key = store.active_epoch.and_then(|epoch| {
            store
                .keys
                .get(&epoch)
                .and_then(|keys| keys.draft.clone())
                .map(|key| (epoch, key))
        });
        let vault_id = store.config.vault_id;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (change, record) in changes.into_iter().zip(records) {
            match change {
                RemoteDraftChange::Head {
                    draft_id,
                    branch_id,
                    revision_id,
                    parent_revision_id,
                    sealed_record,
                    attachment_ids,
                    expires_at_ms,
                    ..
                } => {
                    let terminal: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM draft_sync_terminals WHERE draft_id=?)",
                        [draft_id.to_string()],
                        |row| row.get(0),
                    )?;
                    if terminal {
                        continue;
                    }
                    let Some(record) = record else {
                        summary.quarantined +=
                            usize::from(quarantine_draft_head(&tx, draft_id, revision_id)?);
                        continue;
                    };
                    tx.execute_batch("SAVEPOINT draft_head")?;
                    if attachment_ids != record_attachment_ids(&record) {
                        tx.execute_batch("ROLLBACK TO draft_head; RELEASE draft_head")?;
                        summary.quarantined +=
                            usize::from(quarantine_draft_head(&tx, draft_id, revision_id)?);
                        continue;
                    }
                    let force_conflict = match own_head(
                        &tx,
                        draft_id,
                        branch_id,
                        revision_id,
                        parent_revision_id,
                        &sealed_record,
                    )? {
                        OwnHead::Accepted(local_revision) => {
                            if let Some(base) = parent_revision_id
                                && base != revision_id
                            {
                                retire_direct_successor_intent(
                                    &tx,
                                    draft_id,
                                    branch_id,
                                    base,
                                    revision_id,
                                )?;
                            }
                            store_merge_base(&tx, &record)?;
                            acknowledge_revision(
                                &tx,
                                draft_id,
                                revision_id,
                                local_revision,
                                branch_id,
                                expires_at_ms,
                            )?;
                            summary.own_echoes += 1;
                            tx.execute_batch("RELEASE draft_head")?;
                            continue;
                        }
                        OwnHead::Stale => {
                            summary.stale_own_heads += 1;
                            tx.execute_batch("RELEASE draft_head")?;
                            continue;
                        }
                        OwnHead::Ignore => {
                            tx.execute_batch("RELEASE draft_head")?;
                            continue;
                        }
                        OwnHead::Deferred => {
                            if let Err(error) = store_deferred_head(&tx, branch_id, &record) {
                                if error == Error::Crypto {
                                    tx.execute_batch("ROLLBACK TO draft_head; RELEASE draft_head")?;
                                    summary.quarantined += usize::from(quarantine_draft_head(
                                        &tx,
                                        draft_id,
                                        revision_id,
                                    )?);
                                    continue;
                                }
                                return Err(error);
                            }
                            tx.execute_batch("RELEASE draft_head")?;
                            continue;
                        }
                        OwnHead::Ambiguous => true,
                        OwnHead::Other => false,
                    };
                    remove_deferred_head(&tx, draft_id, branch_id)?;
                    let encoded_record =
                        serde_json::to_vec(&record).map_err(|_| Error::Database)?;
                    let existing_conflict: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM draft_sync_conflicts WHERE remote_draft_id=? AND branch_id=? AND record=?)",
                        params![draft_id.to_string(), branch_id.to_string(), encoded_record],
                        |row| row.get(0),
                    )?;
                    match apply_head(
                        &tx,
                        branch_id,
                        expires_at_ms,
                        attachment_ids,
                        record,
                        HeadContext {
                            vault_id,
                            merge_key: merge_key.as_ref(),
                            force_conflict,
                        },
                    ) {
                        Ok(HeadApplied::Adopted) => summary.adopted += 1,
                        Ok(HeadApplied::Merged) => summary.merged += 1,
                        Ok(HeadApplied::Conflict) => {
                            summary.conflicts += usize::from(!existing_conflict)
                        }
                        Ok(HeadApplied::Ignored) => {}
                        Err(Error::Crypto) => {
                            tx.execute_batch("ROLLBACK TO draft_head; RELEASE draft_head")?;
                            summary.quarantined +=
                                usize::from(quarantine_draft_head(&tx, draft_id, revision_id)?);
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                    tx.execute_batch("RELEASE draft_head")?;
                }
                RemoteDraftChange::BranchClosed {
                    draft_id,
                    branch_id,
                } => {
                    remove_deferred_head(&tx, draft_id, branch_id)?;
                    tx.execute(
                        "DELETE FROM draft_review_scan_proofs WHERE draft_id=? AND branch_id=?",
                        params![draft_id.to_string(), branch_id.to_string()],
                    )?;
                    let was_open: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND branch_id=? AND branch_closed=0) OR EXISTS(SELECT 1 FROM draft_sync_conflicts WHERE remote_draft_id=? AND branch_id=?)",
                        params![draft_id.to_string(), branch_id.to_string(), draft_id.to_string(), branch_id.to_string()],
                        |row| row.get(0),
                    )?;
                    let removed = tx.execute(
                        "DELETE FROM draft_sync_merge_fallbacks WHERE draft_id=? AND branch_id=?",
                        params![draft_id.to_string(), branch_id.to_string()],
                    )?;
                    if removed != 0 {
                        remove_media_references(&tx, "fallback", &draft_id.to_string())?;
                    }
                    summary.branches_closed += usize::from(was_open || removed != 0);
                    remove_media_references(&tx, "conflict", &branch_id.to_string())?;
                    tx.execute(
                        "DELETE FROM draft_sync_conflicts WHERE remote_draft_id=? AND branch_id=?",
                        params![draft_id.to_string(), branch_id.to_string()],
                    )?;
                    remove_pending_resolve(&tx, draft_id, branch_id)?;
                    tx.execute(
                        "UPDATE draft_sync SET branch_closed=1 WHERE draft_id=? AND branch_id=?",
                        params![draft_id.to_string(), branch_id.to_string()],
                    )?;
                }
                RemoteDraftChange::Terminal {
                    draft_id,
                    reason,
                    command_id,
                } => {
                    clear_deferred_heads(&tx, draft_id)?;
                    tx.execute(
                        "DELETE FROM draft_legacy_review_barriers WHERE draft_id=?",
                        [draft_id.to_string()],
                    )?;
                    tx.execute(
                        "DELETE FROM draft_review_scan_proofs WHERE draft_id=?",
                        [draft_id.to_string()],
                    )?;
                    tx.execute(
                        "DELETE FROM draft_sync_merge_fallbacks WHERE draft_id=?",
                        [draft_id.to_string()],
                    )?;
                    remove_media_references(&tx, "fallback", &draft_id.to_string())?;
                    let changed: bool = tx.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM draft_sync_terminals WHERE draft_id=? AND reason=? AND (command_id IS ? OR ? IS NULL))",
                        params![draft_id.to_string(), terminal_code(reason), command_id.map(|id| id.to_string()), command_id.map(|id| id.to_string())],
                        |row| row.get(0),
                    )?;
                    summary.terminals += usize::from(changed);
                    tx.execute(
                        "INSERT INTO draft_sync_terminals(draft_id,reason,command_id) VALUES(?,?,?) ON CONFLICT(draft_id) DO UPDATE SET reason=excluded.reason,command_id=COALESCE(excluded.command_id,draft_sync_terminals.command_id)",
                        params![draft_id.to_string(), terminal_code(reason), command_id.map(|id| id.to_string())],
                    )?;
                    match reason {
                        DraftTerminalReasonCore::Discarded => remove_terminal_draft(&tx, draft_id)?,
                        DraftTerminalReasonCore::Sent => {
                            let intent: Option<(String, i64)> = tx.query_row(
                                "SELECT command_id,queued FROM draft_send_intents WHERE draft_id=?",
                                [draft_id.to_string()],
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            ).optional()?;
                            match (intent.as_ref(), command_id) {
                                (Some((intent_id, _)), Some(command_id))
                                    if *intent_id != command_id.to_string() =>
                                {
                                    keep_local_after_terminal(&tx, draft_id, "kept-after-sent")?;
                                }
                                (None, _) => {
                                    keep_local_after_terminal(&tx, draft_id, "kept-after-sent")?;
                                }
                                _ => {}
                            }
                        }
                        DraftTerminalReasonCore::Expired => {
                            keep_local_after_terminal(&tx, draft_id, "restored-after-expiry")?
                        }
                    }
                }
            }
        }
        if let Some(next_after) = next_after {
            tx.execute(
                "UPDATE draft_sync_meta SET cursor=? WHERE id=1",
                [next_after],
            )?;
        }
        tx.commit()?;
        drop(store);
        summary.recovery_error = self
            .recover_terminal_send_intents(&mut summary.recovered_sends)
            .err();
        Ok(summary)
    }

    /// Call this only after an entire `after=0` bootstrap has completed. Partial pages never
    /// prove absence and must not call it.
    pub fn finish_draft_bootstrap(&self, seen_draft_ids: &[DraftId]) -> Result<(), Error> {
        let mut store = self.lock()?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids: Vec<String> = tx
            .prepare("SELECT draft_id FROM draft_sync WHERE branch_id IS NOT NULL")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut dirty_absent = Vec::new();
        for id in ids {
            let draft_id = DraftId(parse_uuid(&id)?);
            if !seen_draft_ids.contains(&draft_id) {
                if is_dirty(&tx, draft_id)? {
                    dirty_absent.push(draft_id);
                } else {
                    remove_terminal_draft(&tx, draft_id)?;
                }
            }
        }
        tx.execute(
            "UPDATE draft_sync SET state='synced' WHERE branch_id IS NOT NULL AND state='paused' AND pending_revision_id IS NULL AND pending_sealed_record IS NULL AND authored_dirty=0",
            [],
        )?;
        tx.commit()?;
        drop(store);
        for draft_id in dirty_absent {
            self.resurrect_expired_draft(draft_id)?;
        }
        self.lock()?.conn.execute(
            "UPDATE draft_sync_meta SET bootstrap_complete=1 WHERE id=1",
            [],
        )?;
        Ok(())
    }

    pub fn begin_draft_send(
        &self,
        draft_id: DraftId,
        expected_revision: u64,
        parts: Option<DraftSendParts>,
    ) -> Result<DraftSendGate, Error> {
        self.begin_draft_send_for_group(draft_id, expected_revision, parts, None)
    }

    /// Like `begin_draft_send`, and persists the group fields of a send to two or more members
    /// in the intent, so the remote acceptance sends with them.
    pub fn begin_draft_send_for_group(
        &self,
        draft_id: DraftId,
        expected_revision: u64,
        parts: Option<DraftSendParts>,
        group: Option<GroupDraftSend>,
    ) -> Result<DraftSendGate, Error> {
        self.begin_draft_send_for_group_with_reply(draft_id, expected_revision, parts, group, None)
    }

    /// Like `begin_draft_send_for_group`, and persists `reply_to` in the intent so the remote
    /// acceptance queues the reply with the same target. The target must be in the draft's
    /// conversation (after merges), checked here before the intent is written.
    pub fn begin_draft_send_for_group_with_reply(
        &self,
        draft_id: DraftId,
        expected_revision: u64,
        parts: Option<DraftSendParts>,
        group: Option<GroupDraftSend>,
        reply_to: Option<MessageId>,
    ) -> Result<DraftSendGate, Error> {
        let mut store = self.lock()?;
        if draft_send_review_required(&store.conn, draft_id)? {
            return Err(Error::DraftNotSynced);
        }
        let existing: Option<(String, String, i64, Vec<u8>, i64)> = store
            .conn
            .query_row(
                "SELECT revision_id,command_id,queued,sealed_snapshot,expected_revision FROM draft_send_intents WHERE draft_id=?",
                [draft_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        if let Some((revision_id, command_id, queued, snapshot, intent_revision)) = existing {
            if queued == 0 {
                let snapshot: SendIntentSnapshot =
                    serde_json::from_slice(&snapshot).map_err(|_| Error::Database)?;
                let tx = store.conn.transaction()?;
                for attachment_id in &snapshot.attachment_ids {
                    tx.execute(
                        "INSERT OR IGNORE INTO draft_media_references(kind,owner_id,attachment_id) VALUES('intent',?,?)",
                        params![command_id, attachment_id.to_string()],
                    )?;
                }
                tx.commit()?;
            }
            return Ok(DraftSendGate {
                reused_intent: true,
                remote: Some(RemoteDraftSend {
                    draft_id,
                    revision_id: parse_uuid(&revision_id)?,
                    command_id: CommandId(parse_uuid(&command_id)?),
                    expected_revision: u64::try_from(intent_revision)
                        .map_err(|_| Error::Database)?,
                }),
            });
        }
        let row: Option<(Option<String>, Option<String>, i64)> = store
            .conn
            .query_row(
                "SELECT accepted_revision_id,pending_revision_id,authored_dirty FROM draft_sync WHERE draft_id=?",
                [draft_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((accepted, pending, dirty)) = row else {
            return Ok(DraftSendGate {
                remote: None,
                reused_intent: false,
            });
        };
        if accepted.is_none() {
            let attempted = match pending.as_deref() {
                Some(_) => store.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_push_attempts WHERE draft_id=?)",
                    [draft_id.to_string()],
                    |row| row.get(0),
                )?,
                None => false,
            };
            if attempted {
                return Err(Error::DraftNotSynced);
            }
            return Ok(DraftSendGate {
                remote: None,
                reused_intent: false,
            });
        }
        if dirty != 0 || pending.is_some() {
            return Err(Error::DraftNotSynced);
        }
        let revision_id = parse_uuid(&accepted.ok_or(Error::DraftNotSynced)?)?;
        let command_id = CommandId::new();
        let draft = crate::load_compose_draft(&store.conn, "draft_id", &draft_id.to_string())?
            .ok_or(Error::NotFound)?;
        if draft.revision != expected_revision {
            return Err(Error::StaleDraft {
                current_revision: draft.revision,
            });
        }
        if let Some(route) = draft.route.as_ref() {
            let gateway = match route {
                GatewayRoute::Carrier {
                    gateway_device_id, ..
                }
                | GatewayRoute::RcsLink { gateway_device_id } => *gateway_device_id,
            };
            if let Some(check) = crate::rcs_group::check_linked_group_send(
                &store.conn,
                draft.conversation_id,
                &draft.recipients,
                false,
                group.as_ref().and_then(|g| g.expected_member_revision),
                gateway,
            )? {
                match check.refusal {
                    Some(LinkedGroupRefusal::Withdrawn) => {
                        return Err(Error::InvalidRequest("group withdrawn"));
                    }
                    Some(LinkedGroupRefusal::NotLinkOwner) => {
                        return Err(Error::InvalidRequest("group route"));
                    }
                    Some(LinkedGroupRefusal::MembersChanged) => {
                        return Err(Error::GroupMembersChanged);
                    }
                    None => {}
                }
                if parts.is_some() {
                    return Err(Error::InvalidRequest("group split"));
                }
            }
        } else if let Some(linked) =
            crate::rcs_group::linked_group(&store.conn, draft.conversation_id)?
        {
            if linked.state == crate::GroupLinkState::Withdrawn {
                return Err(Error::InvalidRequest("group withdrawn"));
            }
            return Err(Error::InvalidRequest("route"));
        }
        if let Some(parts) = parts.as_ref() {
            crate::validate_draft_send_parts(&draft, parts)?;
        }
        crate::compose_references(&store.conn, &draft.attachment_ids)?;
        if let Some(target) = reply_to {
            crate::validate_reply_target(&store.conn, draft.conversation_id, target)?;
        }
        let attachment_ids = draft.attachment_ids.clone();
        // The stored draft's name is authoritative, so the accepted send matches the stored draft.
        let group = group.map(|group| GroupDraftSend {
            group_name: draft.group_name.clone(),
            ..group
        });
        let snapshot = serde_json::to_vec(&SendIntentSnapshot {
            conversation_id: draft.conversation_id,
            text: draft.text,
            recipients: draft.recipients,
            attachment_ids: draft.attachment_ids,
            route: draft.route,
            parts,
            group,
            reply_to,
        })
        .map_err(|_| Error::Database)?;
        let tx = store.conn.transaction()?;
        tx.execute(
            "INSERT INTO draft_send_intents(draft_id,revision_id,command_id,expected_revision,sealed_snapshot,queued) VALUES(?,?,?,?,?,0)",
            params![draft_id.to_string(), revision_id.to_string(), command_id.to_string(), i64::try_from(expected_revision).map_err(|_| Error::Database)?, snapshot],
        )?;
        for attachment_id in &attachment_ids {
            tx.execute(
                "INSERT OR IGNORE INTO draft_media_references(kind,owner_id,attachment_id) VALUES('intent',?,?)",
                params![command_id.to_string(), attachment_id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(DraftSendGate {
            reused_intent: false,
            remote: Some(RemoteDraftSend {
                draft_id,
                revision_id,
                command_id,
                expected_revision,
            }),
        })
    }

    /// Drops a locally unqueued intent only after a definitive server rejection for that command.
    pub fn abort_draft_send_intent(
        &self,
        draft_id: DraftId,
        command_id: CommandId,
    ) -> Result<(), Error> {
        self.lock()?.conn.execute(
            "DELETE FROM draft_send_intents WHERE draft_id=? AND command_id=? AND queued=0",
            params![draft_id.to_string(), command_id.to_string()],
        )?;
        self.lock()?.conn.execute(
            "DELETE FROM draft_media_references WHERE kind='intent' AND owner_id=? AND NOT EXISTS(SELECT 1 FROM draft_send_intents WHERE command_id=? AND queued=0)",
            params![command_id.to_string(), command_id.to_string()],
        )?;
        Ok(())
    }

    /// Replays the narrow crash window after a sent terminal commits but before its matching
    /// immutable intent has been queued. The command ID remains the queue idempotency key.
    fn recover_terminal_send_intents(&self, recovered: &mut usize) -> Result<(), Error> {
        let intents: Vec<(String, String, i64, Vec<u8>)> = {
            let store = self.lock()?;
            store.conn.prepare(
                "SELECT i.draft_id,i.command_id,i.expected_revision,i.sealed_snapshot FROM draft_send_intents i JOIN draft_sync_terminals t ON t.draft_id=i.draft_id WHERE t.reason='sent' AND t.command_id=i.command_id AND i.queued=0",
            )?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect::<Result<_, _>>()?
        };
        for (draft_id, command_id, expected_revision, snapshot) in intents {
            let parts = serde_json::from_slice::<SendIntentSnapshot>(&snapshot)
                .map_err(|_| Error::Database)?
                .parts;
            self.send_compose_draft_accepted_with_parts(
                DraftId(parse_uuid(&draft_id)?),
                u64::try_from(expected_revision).map_err(|_| Error::Database)?,
                CommandId(parse_uuid(&command_id)?),
                parts,
            )?;
            *recovered += 1;
        }
        Ok(())
    }

    pub fn send_compose_draft_accepted(
        &self,
        draft_id: DraftId,
        expected_revision: u64,
        command_id: CommandId,
    ) -> Result<(), Error> {
        self.send_compose_draft_accepted_with_parts(draft_id, expected_revision, command_id, None)
    }

    /// Returns the durable number of messages for this exact send intent.
    pub fn draft_send_intent_parts_count(
        &self,
        draft_id: DraftId,
        command_id: CommandId,
    ) -> Result<Option<u32>, Error> {
        let snapshot: Option<Vec<u8>> = self
            .lock()?
            .conn
            .query_row(
                "SELECT sealed_snapshot FROM draft_send_intents WHERE draft_id=? AND command_id=?",
                params![draft_id.to_string(), command_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        snapshot
            .map(|snapshot| {
                let snapshot: SendIntentSnapshot =
                    serde_json::from_slice(&snapshot).map_err(|_| Error::Database)?;
                match snapshot.parts {
                    None => Ok(1),
                    Some(parts) => u32::try_from(parts.image_groups.len())
                        .map_err(|_| Error::Database)?
                        .checked_add(u32::from(parts.caption))
                        .ok_or(Error::Database),
                }
            })
            .transpose()
    }

    pub fn send_compose_draft_accepted_with_parts(
        &self,
        draft_id: DraftId,
        expected_revision: u64,
        command_id: CommandId,
        parts: Option<DraftSendParts>,
    ) -> Result<(), Error> {
        // Acceptance is durable before this call; existing send machinery remains the only code
        // path allowed to create a local command envelope.
        let store = self.lock()?;
        let matched: Option<(i64, Vec<u8>)> = store
            .conn
            .query_row(
                "SELECT queued,sealed_snapshot FROM draft_send_intents WHERE draft_id=? AND command_id=?",
                params![draft_id.to_string(), command_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if matched.as_ref().is_some_and(|(queued, _)| *queued == 1) {
            return Ok(());
        }
        if matched.is_none() {
            return Err(Error::Conflict);
        }
        // The command/outbox transaction may have committed just before a crash, before the
        // intent flag was updated.  The command id is the durable idempotency key.
        let already_queued: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM commands WHERE command_id=?)",
            [command_id.to_string()],
            |row| row.get(0),
        )?;
        if already_queued {
            store.conn.execute(
                "UPDATE draft_send_intents SET queued=1 WHERE draft_id=?",
                [draft_id.to_string()],
            )?;
            remove_media_references(&store.conn, "intent", &command_id.to_string())?;
            return Ok(());
        }
        let (_, snapshot) = matched.ok_or(Error::Database)?;
        let snapshot: SendIntentSnapshot =
            serde_json::from_slice(&snapshot).map_err(|_| Error::Database)?;
        let draft = ComposeDraft {
            draft_id,
            conversation_id: snapshot.conversation_id,
            text: snapshot.text.clone(),
            recipients: snapshot.recipients.clone(),
            attachment_ids: snapshot.attachment_ids.clone(),
            route: snapshot.route.clone(),
            revision: expected_revision,
            group_name: snapshot
                .group
                .as_ref()
                .and_then(|group| group.group_name.clone()),
        };
        if parts.is_some() && parts != snapshot.parts {
            return Err(Error::Conflict);
        }
        let parts = snapshot.parts;
        let group = snapshot.group;
        let reply_to = snapshot.reply_to;
        drop(store);
        self.send_compose_draft_snapshot(
            draft_id,
            expected_revision,
            command_id,
            draft,
            parts.as_ref(),
            group.as_ref(),
            reply_to,
        )?;
        self.lock()?.conn.execute(
            "UPDATE draft_send_intents SET queued=1 WHERE draft_id=?",
            [draft_id.to_string()],
        )?;
        self.lock()?.conn.execute(
            "DELETE FROM draft_media_references WHERE kind='intent' AND owner_id=?",
            [command_id.to_string()],
        )?;
        Ok(())
    }

    /// Resolves the conflict versions of `draft_id`. `None` keeps the local content; `Some`
    /// applies that version locally. Either way the local content is re-sealed as an authored
    /// revision, and the push closes the other same-identity conflict branches.
    pub fn resolve_draft_conflict(
        &self,
        draft_id: DraftId,
        keep_branch: Option<Uuid>,
    ) -> Result<ComposeDraft, Error> {
        let mut guard = self.lock()?;
        let vault_id = guard.config.vault_id;
        let (epoch, key) = guard
            .active_epoch
            .and_then(|epoch| {
                guard
                    .keys
                    .get(&epoch)
                    .and_then(|keys| keys.draft.clone())
                    .map(|key| (epoch, key))
            })
            .ok_or(Error::KeysUnavailable)?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let deferred: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM draft_deferred_heads WHERE draft_id=?1) OR EXISTS(SELECT 1 FROM draft_legacy_review_barriers WHERE draft_id=?1)",
            [draft_id.to_string()],
            |r| r.get(0),
        )?;
        if deferred {
            return Err(Error::DraftNotSynced);
        }
        let current = crate::load_compose_draft(&tx, "draft_id", &draft_id.to_string())?
            .ok_or(Error::NotFound)?;
        let tracked_branch = sync_row(&tx, draft_id)?.and_then(|row| row.branch_id);
        let rows = conflicts(&tx, draft_id)?;
        let mut next = current.clone();
        let mut identity_base = None;
        if let Some(branch_id) = keep_branch {
            let (_, record) = rows
                .iter()
                .find(|(id, _)| *id == branch_id)
                .ok_or(Error::NotFound)?;
            next = ComposeDraft {
                draft_id,
                conversation_id: current.conversation_id,
                text: record.text.clone(),
                recipients: record.recipients.clone(),
                attachment_ids: record_attachment_ids(record),
                route: record.route.clone(),
                revision: current.revision.checked_add(1).ok_or(Error::Database)?,
                group_name: record.group_name.clone(),
            };
            tx.execute(
                "UPDATE compose_drafts SET text=?,recipients=?,attachment_ids=?,route=?,revision=?,group_name=? WHERE draft_id=?",
                params![
                    next.text,
                    json_string(&next.recipients)?,
                    json_string(&next.attachment_ids)?,
                    route_json(&next.route)?,
                    revision_i64(next.revision)?,
                    next.group_name,
                    draft_id.to_string()
                ],
            )?;
            tx.execute(
                "DELETE FROM draft_sync_conflicts WHERE draft_id=? AND branch_id=?",
                params![draft_id.to_string(), branch_id.to_string()],
            )?;
            remove_media_references(&tx, "conflict", &branch_id.to_string())?;
            if record.draft_id == draft_id {
                identity_base = Some((branch_id, record.revision_id));
            }
        }
        fence_prior_local_revisions(&tx, draft_id)?;
        seal_pending(&tx, &next, true, vault_id, epoch, &key)?;
        // Versions from another remote identity cannot be closed by this draft's push.
        let effective_target = identity_base
            .as_ref()
            .map(|(branch_id, _)| *branch_id)
            .or(tracked_branch);
        let mut resolves: Vec<Uuid> = rows
            .iter()
            .filter(|(branch_id, record)| {
                record.draft_id == draft_id && effective_target != Some(*branch_id)
            })
            .map(|(branch_id, _)| *branch_id)
            .collect();
        if let Some(branch_id) =
            tracked_branch.filter(|branch_id| Some(*branch_id) != effective_target)
        {
            resolves.push(branch_id);
        }
        resolves.sort_unstable();
        resolves.dedup();
        for (branch_id, _) in rows
            .iter()
            .filter(|(_, record)| record.draft_id != draft_id)
        {
            tx.execute(
                "DELETE FROM draft_sync_conflicts WHERE draft_id=? AND branch_id=?",
                params![draft_id.to_string(), branch_id.to_string()],
            )?;
            remove_media_references(&tx, "conflict", &branch_id.to_string())?;
        }
        let resolves_json = if resolves.is_empty() {
            None
        } else {
            Some(json_string(&resolves)?)
        };
        tx.execute(
            "UPDATE draft_sync SET resolves_json=?,branch_closed=0 WHERE draft_id=?",
            params![resolves_json, draft_id.to_string()],
        )?;
        if let Some((branch_id, revision_id)) = identity_base {
            tx.execute(
                "UPDATE draft_sync SET branch_id=?,branch_closed=0,accepted_revision_id=? WHERE draft_id=?",
                params![
                    branch_id.to_string(),
                    revision_id.to_string(),
                    draft_id.to_string()
                ],
            )?;
        }
        tx.commit()?;
        drop(guard);
        self.compose_draft(draft_id)?.ok_or(Error::NotFound)
    }

    pub fn draft_sync_status(&self, draft_id: DraftId) -> Result<DraftSyncStatus, Error> {
        let store = self.lock()?;
        let row: Option<DraftSyncStatusRow> = store
            .conn
            .query_row(
                "SELECT state,expires_at_ms,notice,accepted_revision_id,EXISTS(SELECT 1 FROM draft_push_attempts a WHERE a.draft_id=draft_sync.draft_id) FROM draft_sync WHERE draft_id=?",
                [draft_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (state, expires_at_ms, notice, accepted_revision_id, pending_attempted) =
            row.unwrap_or(("local_only".into(), None, None, None, false));
        let conflicts = conflicts(&store.conn, draft_id)?
            .iter()
            .map(|(branch_id, record)| conflict_version(*branch_id, record))
            .collect();
        Ok(DraftSyncStatus {
            state: state_from_code(&state),
            expires_at_ms,
            conflicts,
            notice: notice.as_deref().and_then(notice_from_code),
            send_requires_connection: accepted_revision_id.is_some() || pending_attempted,
        })
    }

    pub fn acknowledge_draft_notice(&self, draft_id: DraftId) -> Result<(), Error> {
        self.lock()?.conn.execute(
            "UPDATE draft_sync SET notice=NULL WHERE draft_id=?",
            [draft_id.to_string()],
        )?;
        Ok(())
    }

    /// Records a transfer failure reported by the host. The fact only affects the presentation
    /// mapping until the attachment's state advances or the host clears it.
    pub fn record_draft_attachment_transfer_failure(
        &self,
        attachment_id: AttachmentId,
        direction: DraftTransferDirection,
    ) -> Result<(), Error> {
        let store = self.lock()?;
        if attachment_row(&store.conn, attachment_id)?.is_none() {
            return Err(Error::NotFound);
        }
        store.conn.execute(
            "INSERT INTO draft_attachment_failures(attachment_id,direction) VALUES(?,?) ON CONFLICT(attachment_id) DO UPDATE SET direction=excluded.direction",
            params![attachment_id.to_string(), transfer_code(direction)],
        )?;
        Ok(())
    }

    /// Clears a recorded transfer failure, for example when the host retries the transfer.
    pub fn clear_draft_attachment_transfer_failure(
        &self,
        attachment_id: AttachmentId,
    ) -> Result<(), Error> {
        self.lock()?.conn.execute(
            "DELETE FROM draft_attachment_failures WHERE attachment_id=?",
            [attachment_id.to_string()],
        )?;
        Ok(())
    }

    pub fn draft_attachment_states(
        &self,
        draft_id: DraftId,
    ) -> Result<Vec<(AttachmentId, DraftAttachmentState)>, Error> {
        let store = self.lock()?;
        let ids: String = store
            .conn
            .query_row(
                "SELECT attachment_ids FROM compose_drafts WHERE draft_id=?",
                [draft_id.to_string()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let ids: Vec<AttachmentId> = serde_json::from_str(&ids).map_err(|_| Error::Database)?;
        let sync_enabled = sync_row(&store.conn, draft_id)?
            .is_some_and(|row| !matches!(row.state.as_str(), "local_only" | "paused"));
        ids.into_iter()
            .map(|id| Ok((id, attachment_state(&store, id, sync_enabled)?)))
            .collect()
    }
}

/// Restores the durable pins for interrupted pre-transaction intent creation before callers can
/// discard ciphertext. Snapshot contents, rather than the mutable compose row, remain authority.
pub(crate) fn repair_unqueued_intent_media_references(conn: &mut Connection) -> Result<(), Error> {
    const REPAIR_BATCH: usize = 100;
    let mut after = String::new();
    loop {
        let tx = conn.transaction()?;
        let intents = {
            let mut statement = tx.prepare(
                "SELECT command_id,sealed_snapshot FROM draft_send_intents WHERE queued=0 AND command_id>? ORDER BY command_id LIMIT ?",
            )?;
            statement
                .query_map(params![after, REPAIR_BATCH as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let Some((last_command_id, _)) = intents.last() else {
            tx.commit()?;
            return Ok(());
        };
        after = last_command_id.clone();
        for (command_id, snapshot) in intents {
            let snapshot: SendIntentSnapshot =
                serde_json::from_slice(&snapshot).map_err(|_| Error::Database)?;
            for attachment_id in snapshot.attachment_ids {
                tx.execute(
                    "INSERT OR IGNORE INTO draft_media_references(kind,owner_id,attachment_id) VALUES('intent',?,?)",
                    params![command_id, attachment_id.to_string()],
                )?;
            }
        }
        tx.commit()?;
    }
}

/// Presentation mapping for one attachment of a compose draft. Missing rows are media that is
/// still being prepared; storage-policy removal and missing local bytes are `Unavailable`.
fn attachment_state(
    store: &Store,
    id: AttachmentId,
    sync_enabled: bool,
) -> Result<DraftAttachmentState, Error> {
    let conn = &store.conn;
    let unavailable_resurrection: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM draft_sync_resurrection_attachments WHERE new_attachment_id=? AND available=0)",
        [id.to_string()],
        |r| r.get(0),
    )?;
    if unavailable_resurrection {
        return Ok(DraftAttachmentState::Unavailable);
    }
    let Some(row) = attachment_row(conn, id)? else {
        return Ok(DraftAttachmentState::Saving);
    };
    let removed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM attachment_remote_state WHERE attachment_id=? AND removed_by_storage_policy=1)",
        [id.to_string()],
        |r| r.get(0),
    )?;
    if removed {
        return Ok(DraftAttachmentState::Unavailable);
    }
    let failure: Option<String> = conn
        .query_row(
            "SELECT direction FROM draft_attachment_failures WHERE attachment_id=?",
            [id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let has_bytes = media::cipher_path(&store.media_dir, id).exists();
    Ok(match row.state {
        AttachmentState::PendingDownload => {
            if failure.as_deref() == Some("download") {
                DraftAttachmentState::DownloadFailed
            } else {
                DraftAttachmentState::Downloading
            }
        }
        _ if !has_bytes
            && !(row.state == AttachmentState::Available && row.remote_object_id.is_some()) =>
        {
            DraftAttachmentState::Unavailable
        }
        AttachmentState::PendingUpload if sync_enabled && failure.as_deref() == Some("upload") => {
            DraftAttachmentState::UploadFailed
        }
        AttachmentState::PendingUpload if sync_enabled => DraftAttachmentState::Waiting,
        AttachmentState::PendingUpload => DraftAttachmentState::Local,
        AttachmentState::Uploaded => DraftAttachmentState::Uploaded,
        AttachmentState::Available if row.remote_object_id.is_some() => {
            DraftAttachmentState::Uploaded
        }
        AttachmentState::Available => DraftAttachmentState::Local,
    })
}

enum HeadApplied {
    Adopted,
    Merged,
    Conflict,
    Ignored,
}

struct HeadContext<'a> {
    vault_id: VaultId,
    merge_key: Option<&'a (u32, PurposeKey)>,
    force_conflict: bool,
}

/// Stores or adopts one verified remote head. A head never overwrites locally dirty content.
fn apply_head(
    conn: &Connection,
    branch_id: Uuid,
    expires_at_ms: i64,
    attachment_ids: Vec<AttachmentId>,
    record: DraftRecordV1,
    context: HeadContext<'_>,
) -> Result<HeadApplied, Error> {
    if attachment_ids != record_attachment_ids(&record) {
        return Err(Error::Crypto);
    }
    let draft_id = record.draft_id;
    if is_retired_draft(conn, draft_id)? || discard_pending(conn, draft_id)? {
        return Ok(HeadApplied::Ignored);
    }
    install_remote_attachments(conn, &record)?;
    if crate::load_compose_draft(conn, "draft_id", &draft_id.to_string())?.is_some() {
        if context.force_conflict {
            store_conflict(conn, draft_id, branch_id, &record)?;
            return Ok(HeadApplied::Conflict);
        }
        if let Some(sync) = sync_row(conn, draft_id)? {
            if sync.state == "review_pending" && sync.branch_id != Some(branch_id) {
                store_conflict(conn, draft_id, branch_id, &record)?;
                return Ok(HeadApplied::Conflict);
            }
            if sync.branch_id == Some(branch_id)
                && sync.accepted_revision == Some(record.revision_id)
            {
                acknowledge_echo(conn, &record, branch_id, expires_at_ms)?;
                return Ok(HeadApplied::Ignored);
            }
            if (sync.branch_id.is_some() && sync.branch_id != Some(branch_id)) || sync.dirty {
                if let Some((epoch, key)) = context.merge_key
                    && try_merge_head(
                        conn,
                        draft_id,
                        branch_id,
                        expires_at_ms,
                        &record,
                        context.vault_id,
                        *epoch,
                        key,
                    )?
                {
                    return Ok(HeadApplied::Merged);
                }
                store_conflict(conn, draft_id, branch_id, &record)?;
                return Ok(HeadApplied::Conflict);
            }
        } else if is_dirty(conn, draft_id)? {
            store_conflict(conn, draft_id, branch_id, &record)?;
            return Ok(HeadApplied::Conflict);
        }
        conn.execute(
            "UPDATE compose_drafts SET text=?,recipients=?,attachment_ids=?,route=?,group_name=?,revision=revision+1 WHERE draft_id=?",
            params![
                record.text,
                json_string(&record.recipients)?,
                json_string(&record_attachment_ids(&record))?,
                route_json(&record.route)?,
                record.group_name,
                draft_id.to_string()
            ],
        )?;
        mark_synced(conn, &record, branch_id, expires_at_ms)?;
        return Ok(HeadApplied::Adopted);
    }
    let conversation =
        matching_conversation(conn, &record.recipients)?.unwrap_or_else(ConversationId::new);
    if let Some(local) =
        crate::load_compose_draft(conn, "conversation_id", &conversation.to_string())?
    {
        if !is_blank(conn, &local)? {
            store_conflict(conn, local.draft_id, branch_id, &record)?;
            return Ok(HeadApplied::Conflict);
        }
        retire_blank_draft(conn, local.draft_id)?;
    }
    insert_adopted(conn, conversation, &record, branch_id, expires_at_ms)?;
    Ok(HeadApplied::Adopted)
}

fn store_conflict(
    conn: &Connection,
    local_draft_id: DraftId,
    branch_id: Uuid,
    record: &DraftRecordV1,
) -> Result<(), Error> {
    let json = serde_json::to_vec(record).map_err(|_| Error::Database)?;
    remove_media_references(conn, "conflict", &branch_id.to_string())?;
    conn.execute(
        "INSERT INTO draft_sync_conflicts(draft_id,remote_draft_id,branch_id,record) VALUES(?,?,?,?) ON CONFLICT(draft_id,branch_id) DO UPDATE SET remote_draft_id=excluded.remote_draft_id,record=excluded.record",
        params![local_draft_id.to_string(), record.draft_id.to_string(), branch_id.to_string(), json],
    )?;
    add_media_references(
        conn,
        "conflict",
        &branch_id.to_string(),
        &record_attachment_ids(record),
    )?;
    if local_draft_id == record.draft_id {
        conn.execute(
            "UPDATE draft_sync SET state=CASE WHEN (SELECT supported FROM draft_sync_meta WHERE id=1)=0 THEN 'paused' WHEN pending_revision_id IS NULL THEN 'synced' ELSE 'syncing' END WHERE draft_id=?1 AND state='review_pending' AND branch_id IS NOT NULL AND branch_id!=?2 AND NOT EXISTS(SELECT 1 FROM draft_legacy_review_barriers WHERE draft_id=?1)",
            params![local_draft_id.to_string(), branch_id.to_string()],
        )?;
    }
    Ok(())
}

/// Preserve a locally authored draft as a conflict before converging its conversation.
pub(crate) fn preserve_conversation_merge_draft(
    conn: &Connection,
    survivor: DraftId,
    source: &ComposeDraft,
) -> Result<(), Error> {
    for (_, record) in conflicts(conn, source.draft_id)? {
        store_conflict(conn, survivor, Uuid::new_v4(), &record)?;
    }
    let attachments = source
        .attachment_ids
        .iter()
        .map(|id| {
            let row = attachment_row(conn, *id)?.ok_or(Error::NotFound)?;
            Ok(DraftRecordAttachmentV1 {
                attachment_id: *id,
                media_type: row.media_type,
                display_name: row.display_name,
                plaintext_bytes: row.plaintext_bytes,
                ciphertext_bytes: row.ciphertext_bytes,
                ciphertext_sha256: row.ciphertext_sha256,
                stream_version: u32::from(crate::media::STREAM_VERSION),
                file_key: row.file_key.to_vec(),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let record = DraftRecordV1 {
        version: 1,
        draft_id: source.draft_id,
        revision_id: Uuid::new_v4(),
        text: source.text.clone(),
        recipients: source.recipients.clone(),
        route: source.route.clone(),
        attachments,
        authored_at_ms: now_ms(),
        group_name: source.group_name.clone(),
    };
    store_conflict(conn, survivor, Uuid::new_v4(), &record)
}

fn insert_adopted(
    conn: &Connection,
    conversation: ConversationId,
    record: &DraftRecordV1,
    branch_id: Uuid,
    expires_at_ms: i64,
) -> Result<(), Error> {
    let has_messages: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id=?)",
        params![conversation.to_string()],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO compose_drafts(draft_id,conversation_id,text,recipients,attachment_ids,route,revision,group_name,draft_only) VALUES(?,?,?,?,?,?,0,?,?)",
        params![
            record.draft_id.to_string(),
            conversation.to_string(),
            record.text,
            json_string(&record.recipients)?,
            json_string(&record_attachment_ids(record))?,
            route_json(&record.route)?,
            record.group_name,
            i64::from(!has_messages)
        ],
    )?;
    mark_synced(conn, record, branch_id, expires_at_ms)
}

fn mark_synced(
    conn: &Connection,
    record: &DraftRecordV1,
    branch_id: Uuid,
    expires_at_ms: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO draft_sync(draft_id,branch_id,accepted_revision_id,authored_dirty,expires_at_ms,state) VALUES(?,?,?,0,?,'synced') ON CONFLICT(draft_id) DO UPDATE SET branch_id=excluded.branch_id,branch_closed=0,accepted_revision_id=excluded.accepted_revision_id,pending_revision_id=NULL,pending_sealed_record=NULL,authored_dirty=0,expires_at_ms=excluded.expires_at_ms,state=CASE WHEN draft_sync.state='review_pending' THEN draft_sync.state ELSE 'synced' END",
        params![
            record.draft_id.to_string(),
            branch_id.to_string(),
            record.revision_id.to_string(),
            expires_at_ms
        ],
    )?;
    fence_prior_local_revisions(conn, record.draft_id)?;
    store_merge_base(conn, record)?;
    Ok(())
}

/// An accepted echo acknowledges only the accepted revision; a later local save remains pending.
fn acknowledge_echo(
    conn: &Connection,
    record: &DraftRecordV1,
    branch_id: Uuid,
    expires_at_ms: i64,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE draft_sync SET branch_id=?,branch_closed=0,accepted_revision_id=?,expires_at_ms=?,state=CASE WHEN state='review_pending' THEN state WHEN pending_revision_id IS NULL THEN 'synced' ELSE state END WHERE draft_id=?",
        params![branch_id.to_string(), record.revision_id.to_string(), expires_at_ms, record.draft_id.to_string()],
    )?;
    store_merge_base(conn, record)?;
    Ok(())
}

enum OwnHead {
    Accepted(i64),
    Stale,
    Ignore,
    Deferred,
    Ambiguous,
    Other,
}

fn own_head(
    conn: &Connection,
    draft_id: DraftId,
    branch_id: Uuid,
    revision_id: Uuid,
    parent: Option<Uuid>,
    sealed: &[u8],
) -> Result<OwnHead, Error> {
    let row: Option<OwnHeadRow> =
        conn.query_row(
            "SELECT r.local_revision,d.accepted_local_revision,d.accepted_revision_id,d.branch_id,d.branch_closed,d.pending_revision_id,d.pending_sealed_record,EXISTS(SELECT 1 FROM draft_push_attempts a WHERE a.draft_id=d.draft_id AND a.revision_id=r.revision_id),EXISTS(SELECT 1 FROM draft_sync_terminals t WHERE t.draft_id=d.draft_id) OR d.discard_pending!=0 OR d.state='retired' FROM draft_sync d JOIN draft_sync_revisions r ON r.draft_id=d.draft_id WHERE d.draft_id=? AND r.revision_id=?",
            params![draft_id.to_string(), revision_id.to_string()],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?)),
        ).optional()?;
    let Some((
        local,
        accepted_local,
        accepted,
        branch,
        closed,
        pending,
        pending_sealed,
        attempted,
        fenced,
    )) = row
    else {
        return Ok(OwnHead::Other);
    };
    if fenced {
        return Ok(OwnHead::Ignore);
    }
    if accepted.as_deref() == Some(&revision_id.to_string()) {
        return Ok(if branch.as_deref() == Some(&branch_id.to_string()) {
            OwnHead::Ignore
        } else {
            OwnHead::Other
        });
    }
    let current = pending.as_deref() == Some(&revision_id.to_string());
    if attempted && branch.is_none() {
        return Ok(
            if parent.is_none() && (!current || pending_sealed.as_deref() == Some(sealed)) {
                OwnHead::Deferred
            } else {
                OwnHead::Ignore
            },
        );
    }
    if accepted_local.is_some_and(|revision| local < revision || (local == revision && !current)) {
        return Ok(
            if attempted && branch.as_deref() != Some(&branch_id.to_string()) {
                OwnHead::Ambiguous
            } else {
                OwnHead::Stale
            },
        );
    }
    if !attempted {
        return Ok(if current {
            OwnHead::Ignore
        } else {
            OwnHead::Other
        });
    }
    if current && pending_sealed.as_deref() != Some(sealed) {
        return Ok(OwnHead::Ignore);
    }
    let tracked = closed == 0
        && branch.as_deref() == Some(&branch_id.to_string())
        && parse_optional_uuid(accepted.clone())? == parent;
    if tracked {
        Ok(OwnHead::Accepted(local))
    } else if current {
        Ok(OwnHead::Ignore)
    } else {
        Ok(OwnHead::Ambiguous)
    }
}

fn acknowledge_revision(
    conn: &Connection,
    draft_id: DraftId,
    revision_id: Uuid,
    local_revision: i64,
    branch_id: Uuid,
    expires_at_ms: i64,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE draft_sync SET branch_id=?,branch_closed=0,accepted_revision_id=?,accepted_local_revision=?,pending_revision_id=CASE WHEN pending_revision_id=? THEN NULL ELSE pending_revision_id END,pending_sealed_record=CASE WHEN pending_revision_id=? THEN NULL ELSE pending_sealed_record END,pending_local_revision=CASE WHEN pending_revision_id=? THEN NULL ELSE pending_local_revision END,authored_dirty=CASE WHEN pending_revision_id=? THEN 0 ELSE authored_dirty END,expires_at_ms=?,resolves_json=CASE WHEN pending_revision_id=? THEN NULL ELSE resolves_json END,state=CASE WHEN state='review_pending' THEN state WHEN pending_revision_id=? THEN 'synced' ELSE state END WHERE draft_id=? AND state!='retired' AND (accepted_local_revision IS NULL OR accepted_local_revision<=?)",
        params![branch_id.to_string(), revision_id.to_string(), local_revision, revision_id.to_string(), revision_id.to_string(), revision_id.to_string(), revision_id.to_string(), expires_at_ms, revision_id.to_string(), revision_id.to_string(), draft_id.to_string(), local_revision],
    )?;
    if conn.changes() > 0 {
        let removed = conn.execute(
            "DELETE FROM draft_sync_merge_fallbacks WHERE draft_id=? AND NOT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND pending_revision_id IS NOT NULL)",
            params![draft_id.to_string(), draft_id.to_string()],
        )?;
        if removed != 0 {
            remove_media_references(conn, "fallback", &draft_id.to_string())?;
        }
    }
    Ok(())
}

fn fence_prior_local_revisions(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    conn.execute(
        "UPDATE draft_sync SET accepted_local_revision=COALESCE((SELECT MAX(local_revision) FROM draft_sync_revisions WHERE draft_id=?),accepted_local_revision) WHERE draft_id=?",
        params![draft_id.to_string(), draft_id.to_string()],
    )?;
    Ok(())
}

/// Removes a blank local draft that a remote identity now occupies. A synced one is discarded
/// remotely as well, because its identity would otherwise remain live on the server.
fn retire_blank_draft(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM compose_drafts WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    queue_discard_if_synced(conn, draft_id)?;
    conn.execute(
        "DELETE FROM draft_sync WHERE draft_id=? AND branch_id IS NULL",
        [draft_id.to_string()],
    )?;
    clear_merge_state(conn, draft_id)?;
    Ok(())
}

/// Called by local discard: a draft with a remote branch needs a remote discard.
pub(crate) fn queue_discard_if_synced(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    clear_deferred_heads(conn, draft_id)?;
    conn.execute(
        "DELETE FROM draft_legacy_review_barriers WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_review_scan_proofs WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "UPDATE draft_sync SET discard_pending=1 WHERE draft_id=? AND branch_id IS NOT NULL",
        [draft_id.to_string()],
    )?;
    clear_merge_state(conn, draft_id)?;
    Ok(())
}

/// A local send retires its old remote draft identity before creating the next blank compose
/// draft. A delayed acceptance may still establish that old identity remotely, so retain the
/// discard marker until the host has acknowledged its cleanup.
pub(crate) fn retire_sent_draft(
    conn: &Connection,
    draft_id: DraftId,
    cleared_revision: u64,
    queue_remote_discard: bool,
) -> Result<(), Error> {
    clear_deferred_heads(conn, draft_id)?;
    conn.execute(
        "DELETE FROM draft_legacy_review_barriers WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_review_scan_proofs WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "INSERT INTO draft_sync(draft_id,state,retired_revision,discard_pending) VALUES(?,'retired',?,?) ON CONFLICT(draft_id) DO UPDATE SET pending_revision_id=NULL,pending_sealed_record=NULL,pending_local_revision=NULL,authored_dirty=0,resolves_json=NULL,discard_pending=excluded.discard_pending,state='retired',retired_revision=excluded.retired_revision",
        params![draft_id.to_string(), revision_i64(cleared_revision)?, i64::from(queue_remote_discard)],
    )?;
    clear_merge_state(conn, draft_id)?;
    Ok(())
}

pub(crate) fn is_retired_draft(conn: &Connection, draft_id: DraftId) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND state='retired')",
        [draft_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub(crate) fn retired_draft_revision(
    conn: &Connection,
    draft_id: DraftId,
) -> Result<Option<u64>, Error> {
    conn.query_row(
        "SELECT retired_revision FROM draft_sync WHERE draft_id=? AND state='retired'",
        [draft_id.to_string()],
        |row| row.get::<_, Option<i64>>(0),
    )
    .optional()?
    .flatten()
    .map(|revision| u64::try_from(revision).map_err(|_| Error::Database))
    .transpose()
}

fn matching_conversation(
    conn: &Connection,
    recipients: &[String],
) -> Result<Option<ConversationId>, Error> {
    // An empty recipient set would match every recipient-less draft.
    if recipients.is_empty() {
        return Ok(None);
    }
    let region = conversation_match::identity_region(conn)?;
    crate::conversation_for_compose_recipients(conn, recipients, ConversationId::new(), &region)
}

fn is_blank(conn: &Connection, draft: &ComposeDraft) -> Result<bool, Error> {
    Ok(
        draft.text.is_empty()
            && draft.attachment_ids.is_empty()
            && !is_dirty(conn, draft.draft_id)?,
    )
}

fn is_dirty(conn: &Connection, draft_id: DraftId) -> Result<bool, Error> {
    Ok(sync_row(conn, draft_id)?.is_some_and(|row| row.dirty))
}

fn discard_pending(conn: &Connection, draft_id: DraftId) -> Result<bool, Error> {
    let pending: Option<i64> = conn
        .query_row(
            "SELECT discard_pending FROM draft_sync WHERE draft_id=?",
            [draft_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(pending.unwrap_or(0) != 0)
}

struct SyncRow {
    branch_id: Option<Uuid>,
    branch_closed: bool,
    accepted_revision: Option<Uuid>,
    dirty: bool,
    state: String,
}

type SyncRowColumns = (Option<String>, i64, Option<String>, i64, String);

type DraftSyncStatusRow = (String, Option<i64>, Option<String>, Option<String>, bool);

fn sync_row(conn: &Connection, draft_id: DraftId) -> Result<Option<SyncRow>, Error> {
    let row: Option<SyncRowColumns> = conn
        .query_row(
            "SELECT branch_id,branch_closed,accepted_revision_id,authored_dirty,state FROM draft_sync WHERE draft_id=?",
            [draft_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    row.map(|(branch, branch_closed, accepted, dirty, state)| {
        Ok(SyncRow {
            branch_id: parse_optional_uuid(branch)?,
            branch_closed: branch_closed != 0,
            accepted_revision: parse_optional_uuid(accepted)?,
            dirty: dirty != 0,
            state,
        })
    })
    .transpose()
}

/// Live conflict versions of a local draft, in arrival order.
fn conflicts(conn: &Connection, draft_id: DraftId) -> Result<Vec<(Uuid, DraftRecordV1)>, Error> {
    let rows: Vec<(String, Vec<u8>)> = conn
        .prepare(
            "SELECT branch_id,record FROM draft_sync_conflicts WHERE draft_id=? ORDER BY rowid",
        )?
        .query_map([draft_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    rows.into_iter()
        .map(|(branch, record)| {
            Ok((
                parse_uuid(&branch)?,
                serde_json::from_slice(&record).map_err(|_| Error::Database)?,
            ))
        })
        .collect()
}

fn pending_resolves(conn: &Connection, draft_id: DraftId) -> Result<Vec<Uuid>, Error> {
    let resolves: Option<String> = conn
        .query_row(
            "SELECT resolves_json FROM draft_sync WHERE draft_id=?",
            [draft_id.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    resolves
        .map(|json| serde_json::from_str(&json).map_err(|_| Error::Database))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn remove_pending_resolve(
    conn: &Connection,
    draft_id: DraftId,
    closed_branch_id: Uuid,
) -> Result<(), Error> {
    let mut resolves = pending_resolves(conn, draft_id)?;
    resolves.retain(|branch_id| *branch_id != closed_branch_id);
    conn.execute(
        "UPDATE draft_sync SET resolves_json=? WHERE draft_id=?",
        params![
            (!resolves.is_empty())
                .then(|| json_string(&resolves))
                .transpose()?,
            draft_id.to_string(),
        ],
    )?;
    Ok(())
}

fn conflict_version(branch_id: Uuid, record: &DraftRecordV1) -> DraftConflictVersion {
    DraftConflictVersion {
        branch_id,
        text: record.text.clone(),
        attachment_ids: record_attachment_ids(record),
        recipient_ids: record.recipients.clone(),
        route: record.route.clone(),
    }
}

fn record_attachment_ids(record: &DraftRecordV1) -> Vec<AttachmentId> {
    record
        .attachments
        .iter()
        .map(|attachment| attachment.attachment_id)
        .collect()
}

#[derive(Deserialize)]
struct MergeBase {
    text: String,
    recipients: Vec<String>,
    attachment_ids: Vec<AttachmentId>,
    route: Option<GatewayRoute>,
}

fn store_merge_base(conn: &Connection, record: &DraftRecordV1) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO draft_sync_merge_bases(draft_id,text,recipients,attachment_ids,route) VALUES(?,?,?,?,?) ON CONFLICT(draft_id) DO UPDATE SET text=excluded.text,recipients=excluded.recipients,attachment_ids=excluded.attachment_ids,route=excluded.route",
        params![
            record.draft_id.to_string(),
            record.text,
            json_string(&record.recipients)?,
            json_string(&record_attachment_ids(record))?,
            route_json(&record.route)?,
        ],
    )?;
    Ok(())
}

fn merge_base(conn: &Connection, draft_id: DraftId) -> Result<Option<MergeBase>, Error> {
    let row: Option<(String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT text,recipients,attachment_ids,route FROM draft_sync_merge_bases WHERE draft_id=?",
            [draft_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    row.map(|(text, recipients, attachment_ids, route)| {
        Ok(MergeBase {
            text,
            recipients: serde_json::from_str(&recipients).map_err(|_| Error::Database)?,
            attachment_ids: serde_json::from_str(&attachment_ids).map_err(|_| Error::Database)?,
            route: route.map(|value| decode(value.as_bytes())).transpose()?,
        })
    })
    .transpose()
}

#[allow(clippy::too_many_arguments)]
fn try_merge_head(
    conn: &Connection,
    draft_id: DraftId,
    remote_branch_id: Uuid,
    remote_expires_at_ms: i64,
    remote: &DraftRecordV1,
    vault_id: VaultId,
    epoch: u32,
    key: &PurposeKey,
) -> Result<bool, Error> {
    let Some(base) = merge_base(conn, draft_id)? else {
        return Ok(false);
    };
    if conflicts(conn, draft_id)?
        .iter()
        .any(|(branch_id, record)| record.draft_id == draft_id && *branch_id != remote_branch_id)
    {
        return Ok(false);
    }
    let local = crate::load_compose_draft(conn, "draft_id", &draft_id.to_string())?
        .ok_or(Error::NotFound)?;
    let remote_attachment_ids = record_attachment_ids(remote);
    if base.recipients != local.recipients
        || base.recipients != remote.recipients
        || base.route != local.route
        || base.route != remote.route
        || base.attachment_ids != local.attachment_ids
        || base.attachment_ids != remote_attachment_ids
    {
        return Ok(false);
    }
    let Some(text) = merge_text(&base.text, &local.text, &remote.text) else {
        return Ok(false);
    };
    if text.len() > 64 * 1024 {
        return Ok(false);
    }
    let next = ComposeDraft {
        text,
        revision: local.revision.checked_add(1).ok_or(Error::Database)?,
        ..local
    };
    let effective_target = Some(remote_branch_id);
    let mut resolves = pending_resolves(conn, draft_id)?;
    if let Some(branch_id) = sync_row(conn, draft_id)?
        .and_then(|sync| (!sync.branch_closed).then_some(sync.branch_id).flatten())
        && effective_target != Some(branch_id)
    {
        resolves.push(branch_id);
    }
    resolves.sort_unstable();
    resolves.dedup();
    resolves.retain(|branch_id| effective_target != Some(*branch_id));
    // The protocol permits at most three branch closures on one authored revision.
    if resolves.len() > 3 {
        return Ok(false);
    }
    conn.execute(
        "UPDATE compose_drafts SET text=?,revision=? WHERE draft_id=?",
        params![
            next.text,
            revision_i64(next.revision)?,
            draft_id.to_string()
        ],
    )?;
    // The merged revision is authored on top of the incoming head, not the stale local base.
    // This matches a fast-forward before sealing the next local revision.
    conn.execute(
        "UPDATE draft_sync SET branch_id=?,branch_closed=0,accepted_revision_id=?,expires_at_ms=? WHERE draft_id=?",
        params![
            remote_branch_id.to_string(),
            remote.revision_id.to_string(),
            remote_expires_at_ms,
            draft_id.to_string()
        ],
    )?;
    fence_prior_local_revisions(conn, draft_id)?;
    store_merge_base(conn, remote)?;
    seal_pending(conn, &next, true, vault_id, epoch, key)?;
    conn.execute(
        "UPDATE draft_sync SET resolves_json=?,notice='updated-from-other-device' WHERE draft_id=?",
        params![json_string(&resolves)?, draft_id.to_string()],
    )?;
    let encoded_remote = serde_json::to_vec(remote).map_err(|_| Error::Database)?;
    remove_media_references(conn, "fallback", &draft_id.to_string())?;
    conn.execute(
        "INSERT INTO draft_sync_merge_fallbacks(draft_id,branch_id,record) VALUES(?,?,?) ON CONFLICT(draft_id) DO UPDATE SET branch_id=excluded.branch_id,record=excluded.record",
        params![draft_id.to_string(), remote_branch_id.to_string(), encoded_remote],
    )?;
    add_media_references(
        conn,
        "fallback",
        &draft_id.to_string(),
        &record_attachment_ids(remote),
    )?;
    Ok(true)
}

fn store_deferred_head(
    conn: &Connection,
    branch_id: Uuid,
    record: &DraftRecordV1,
) -> Result<(), Error> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM draft_deferred_heads WHERE draft_id=? AND branch_id=?)",
        params![record.draft_id.to_string(), branch_id.to_string()],
        |row| row.get(0),
    )?;
    if exists {
        return Ok(());
    }
    install_remote_attachments(conn, record)?;
    conn.execute(
        "INSERT INTO draft_deferred_heads(draft_id,branch_id,revision_id,record) VALUES(?,?,?,?)",
        params![
            record.draft_id.to_string(),
            branch_id.to_string(),
            record.revision_id.to_string(),
            serde_json::to_vec(record).map_err(|_| Error::Database)?
        ],
    )?;
    add_media_references(
        conn,
        "deferred",
        &branch_id.to_string(),
        &record_attachment_ids(record),
    )?;
    Ok(())
}

fn remove_deferred_head(
    conn: &Connection,
    draft_id: DraftId,
    branch_id: Uuid,
) -> Result<(), Error> {
    let removed = conn.execute(
        "DELETE FROM draft_deferred_heads WHERE draft_id=? AND branch_id=?",
        params![draft_id.to_string(), branch_id.to_string()],
    )?;
    if removed != 0 {
        remove_media_references(conn, "deferred", &branch_id.to_string())?;
    }
    Ok(())
}

fn clear_deferred_heads(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    let branches: Vec<String> = conn
        .prepare("SELECT branch_id FROM draft_deferred_heads WHERE draft_id=?")?
        .query_map([draft_id.to_string()], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for branch in branches {
        remove_deferred_head(conn, draft_id, parse_uuid(&branch)?)?;
    }
    Ok(())
}

fn promote_deferred_heads(
    conn: &Connection,
    draft_id: DraftId,
    accepted_branch: Uuid,
) -> Result<(), Error> {
    let rows: Vec<(String, Vec<u8>)> = conn
        .prepare("SELECT branch_id,record FROM draft_deferred_heads WHERE draft_id=?")?
        .query_map([draft_id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (branch, encoded) in rows {
        let branch = parse_uuid(&branch)?;
        if branch != accepted_branch {
            let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM draft_sync_conflicts WHERE draft_id=? AND branch_id=?)",
                params![draft_id.to_string(), branch.to_string()], |r| r.get(0))?;
            if !exists {
                let record: DraftRecordV1 =
                    serde_json::from_slice(&encoded).map_err(|_| Error::Database)?;
                store_conflict(conn, draft_id, branch, &record)?;
            }
        }
        remove_deferred_head(conn, draft_id, branch)?;
    }
    Ok(())
}

fn fallback_is_tracked_base(conn: &Connection, draft_id: DraftId) -> Result<bool, Error> {
    let row: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT branch_id,record FROM draft_sync_merge_fallbacks WHERE draft_id=?",
            [draft_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((branch, encoded)) = row else {
        return Ok(false);
    };
    let record: DraftRecordV1 = serde_json::from_slice(&encoded).map_err(|_| Error::Database)?;
    let branch = parse_uuid(&branch)?;
    let sync = sync_row(conn, draft_id)?;
    Ok(sync.is_some_and(|sync| {
        sync.branch_id == Some(branch) && sync.accepted_revision == Some(record.revision_id)
    }))
}

fn promote_distinct_fallback(
    conn: &Connection,
    draft_id: DraftId,
    accepted_branch: Uuid,
) -> Result<(), Error> {
    let branch: Option<String> = conn
        .query_row(
            "SELECT branch_id FROM draft_sync_merge_fallbacks WHERE draft_id=?",
            [draft_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if branch
        .as_deref()
        .map(parse_uuid)
        .transpose()?
        .is_some_and(|branch| branch != accepted_branch)
    {
        promote_merge_fallback(conn, draft_id)?;
    }
    Ok(())
}

fn promote_merge_fallback(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    let fallback: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT branch_id,record FROM draft_sync_merge_fallbacks WHERE draft_id=?",
            [draft_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((branch_id, record)) = fallback else {
        return Ok(());
    };
    let branch_id = parse_uuid(&branch_id)?;
    let record: DraftRecordV1 = serde_json::from_slice(&record).map_err(|_| Error::Database)?;
    let existing: Option<Vec<u8>> = conn
        .query_row(
            "SELECT record FROM draft_sync_conflicts WHERE draft_id=? AND branch_id=?",
            params![draft_id.to_string(), branch_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        let existing: DraftRecordV1 =
            serde_json::from_slice(&existing).map_err(|_| Error::Database)?;
        add_media_references(
            conn,
            "conflict",
            &branch_id.to_string(),
            &record_attachment_ids(&existing),
        )?;
    } else {
        store_conflict(conn, draft_id, branch_id, &record)?;
    }
    conn.execute(
        "DELETE FROM draft_sync_merge_fallbacks WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    remove_media_references(conn, "fallback", &draft_id.to_string())?;
    Ok(())
}

fn merge_text(base: &str, local: &str, remote: &str) -> Option<String> {
    let local_change = text_change(base, local);
    let remote_change = text_change(base, remote);
    if local_change.0 == local_change.1 && local_change.2.is_empty()
        || remote_change.0 == remote_change.1 && remote_change.2.is_empty()
    {
        return None;
    }
    // A full replacement has no stable insertion point to merge against. Keep it for explicit
    // conflict resolution even when both peers happened to choose the same replacement.
    if local_change.0 == 0
        && local_change.1 == base.len()
        && remote_change.0 == 0
        && remote_change.1 == base.len()
    {
        return None;
    }
    if local_change == remote_change {
        let mut merged = String::with_capacity(base.len() + local_change.2.len());
        merged.push_str(base.get(..local_change.0)?);
        merged.push_str(local_change.2);
        merged.push_str(base.get(local_change.1..)?);
        return Some(merged);
    }
    if local_change.1 >= remote_change.0 && remote_change.1 >= local_change.0 {
        return None;
    }
    let (first, second) = if local_change.0 <= remote_change.0 {
        (local_change, remote_change)
    } else {
        (remote_change, local_change)
    };
    let mut merged = String::with_capacity(base.len() + first.2.len() + second.2.len());
    merged.push_str(base.get(..first.0)?);
    merged.push_str(first.2);
    merged.push_str(base.get(first.1..second.0)?);
    merged.push_str(second.2);
    merged.push_str(base.get(second.1..)?);
    Some(merged)
}

fn text_change<'a>(base: &str, edited: &'a str) -> (usize, usize, &'a str) {
    let prefix = base
        .chars()
        .zip(edited.chars())
        .take_while(|(left, right)| left == right)
        .map(|(character, _)| character.len_utf8())
        .sum();
    let suffix = base[prefix..]
        .chars()
        .rev()
        .zip(edited[prefix..].chars().rev())
        .take_while(|(left, right)| left == right)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    let base_end = base.len() - suffix;
    let edited_end = edited.len() - suffix;
    (prefix, base_end, &edited[prefix..edited_end])
}

fn clear_merge_state(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM draft_sync_merge_bases WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_sync_merge_fallbacks WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    remove_media_references(conn, "fallback", &draft_id.to_string())?;
    Ok(())
}

fn parse_uuid(value: &str) -> Result<Uuid, Error> {
    Uuid::parse_str(value).map_err(|_| Error::Database)
}

fn retire_direct_successor_intent(
    conn: &Connection,
    draft_id: DraftId,
    branch_id: Uuid,
    base: Uuid,
    revision_id: Uuid,
) -> Result<(), Error> {
    let command: Option<String> = conn.query_row(
        "SELECT i.command_id FROM draft_send_intents i JOIN draft_sync d ON d.draft_id=i.draft_id JOIN draft_sync_revisions r ON r.draft_id=d.draft_id AND r.revision_id=?4 WHERE i.draft_id=?1 AND i.queued=0 AND i.revision_id=?2 AND d.accepted_revision_id=?2 AND d.branch_id=?3 AND d.branch_closed=0 AND (d.pending_revision_id=?4 OR (d.pending_local_revision>r.local_revision AND EXISTS(SELECT 1 FROM draft_push_attempts a WHERE a.draft_id=d.draft_id AND a.revision_id=?4))) AND NOT EXISTS(SELECT 1 FROM draft_sync_terminals t WHERE t.draft_id=i.draft_id)",
        params![draft_id.to_string(), base.to_string(), branch_id.to_string(), revision_id.to_string()],
        |row| row.get(0),
    ).optional()?;
    if let Some(command) = command {
        conn.execute(
            "DELETE FROM draft_send_intents WHERE draft_id=? AND command_id=? AND queued=0",
            params![draft_id.to_string(), command],
        )?;
        remove_media_references(conn, "intent", &command)?;
    }
    Ok(())
}

fn draft_send_review_required(conn: &Connection, draft_id: DraftId) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=?1 AND state='review_pending') OR EXISTS(SELECT 1 FROM draft_sync_conflicts WHERE draft_id=?1 AND remote_draft_id=?1)",
        [draft_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn parse_optional_uuid(value: Option<String>) -> Result<Option<Uuid>, Error> {
    value.as_deref().map(parse_uuid).transpose()
}

fn canonical_cursor(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && (value == "0" || !value.starts_with('0'))
        && value.parse::<u64>().is_ok()
}

fn quarantine_draft_head(
    conn: &Connection,
    draft_id: DraftId,
    revision_id: Uuid,
) -> Result<bool, Error> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO draft_sync_quarantines(draft_id,revision_id,reason) VALUES(?,?,'invalid_record')",
        params![draft_id.to_string(), revision_id.to_string()],
    )?;
    Ok(inserted != 0)
}

fn remove_terminal_draft(conn: &Connection, draft_id: DraftId) -> Result<(), Error> {
    clear_deferred_heads(conn, draft_id)?;
    conn.execute(
        "DELETE FROM draft_legacy_review_barriers WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_review_scan_proofs WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    clear_merge_state(conn, draft_id)?;
    let branches: Vec<String> = conn
        .prepare(
            "SELECT branch_id FROM draft_sync_conflicts WHERE draft_id=? OR remote_draft_id=?",
        )?
        .query_map(params![draft_id.to_string(), draft_id.to_string()], |row| {
            row.get(0)
        })?
        .collect::<Result<_, _>>()?;
    for branch_id in branches {
        remove_media_references(conn, "conflict", &branch_id)?;
    }
    let intent_commands: Vec<String> = conn
        .prepare("SELECT command_id FROM draft_send_intents WHERE draft_id=?")?
        .query_map([draft_id.to_string()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for command_id in intent_commands {
        remove_media_references(conn, "intent", &command_id)?;
    }
    conn.execute(
        "DELETE FROM draft_sync_conflicts WHERE draft_id=? OR remote_draft_id=?",
        params![draft_id.to_string(), draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_send_intents WHERE draft_id=?",
        [draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM compose_drafts WHERE draft_id=? AND NOT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=? AND state='retired')",
        params![draft_id.to_string(), draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_sync WHERE draft_id=? AND state!='retired'",
        [draft_id.to_string()],
    )?;
    // A retained sync row may still need a late acceptance's local-revision mapping. Once a
    // terminal fully removes that row, no acknowledgement can safely target this draft again.
    conn.execute(
        "DELETE FROM draft_sync_revisions WHERE draft_id=? AND NOT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=?)",
        params![draft_id.to_string(), draft_id.to_string()],
    )?;
    conn.execute(
        "DELETE FROM draft_push_attempts WHERE draft_id=? AND NOT EXISTS(SELECT 1 FROM draft_sync WHERE draft_id=?)",
        params![draft_id.to_string(), draft_id.to_string()],
    )?;
    Ok(())
}

fn add_media_references(
    conn: &Connection,
    kind: &str,
    owner_id: &str,
    attachment_ids: &[AttachmentId],
) -> Result<(), Error> {
    for attachment_id in attachment_ids {
        conn.execute(
            "INSERT OR IGNORE INTO draft_media_references(kind,owner_id,attachment_id) VALUES(?,?,?)",
            params![kind, owner_id, attachment_id.to_string()],
        )?;
    }
    Ok(())
}

fn remove_media_references(conn: &Connection, kind: &str, owner_id: &str) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM draft_media_references WHERE kind=? AND owner_id=?",
        params![kind, owner_id],
    )?;
    Ok(())
}

/// Terminal revisions must never silently erase authored content.  A sent remote terminal can
/// keep the same attachment references (the server still owns them); expiry uses the same local
/// preservation path until the host can reprepare media into a fresh incarnation.
fn keep_local_after_terminal(
    conn: &Connection,
    draft_id: DraftId,
    notice: &str,
) -> Result<(), Error> {
    let Some(draft) = crate::load_compose_draft(conn, "draft_id", &draft_id.to_string())? else {
        return Ok(());
    };
    if !is_dirty(conn, draft_id)? {
        return remove_terminal_draft(conn, draft_id);
    }
    let new_draft_id: Option<String> = conn
        .query_row(
            "SELECT new_draft_id FROM draft_sync_resurrections WHERE old_draft_id=?",
            [draft_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if new_draft_id.is_some() {
        return Ok(());
    }
    let replacement = DraftId::new();
    // The compose table permits one draft per conversation. Remove the terminal row first,
    // but keep its loaded content and resurrection mapping in this transaction.
    remove_terminal_draft(conn, draft_id)?;
    conn.execute(
        "INSERT INTO compose_drafts(draft_id,conversation_id,group_name,text,recipients,attachment_ids,route,revision,draft_only) VALUES(?,?,?,?,?,?,?,0,0)",
        params![replacement.to_string(), draft.conversation_id.to_string(), draft.group_name, draft.text, json_string(&draft.recipients)?, json_string(&draft.attachment_ids)?, route_json(&draft.route)?],
    )?;
    conn.execute(
        "INSERT INTO draft_sync(draft_id,state,notice) VALUES(?,'local_only',?)",
        params![replacement.to_string(), notice],
    )?;
    conn.execute(
        "INSERT INTO draft_sync_resurrections(old_draft_id,new_draft_id) VALUES(?,?)",
        params![draft_id.to_string(), replacement.to_string()],
    )?;
    Ok(())
}

enum ResurrectionAttachment {
    Prepared {
        old: AttachmentId,
        new: AttachmentId,
    },
    Unavailable {
        old: AttachmentId,
        info: crate::AttachmentInfo,
    },
}

const MAX_RESURRECTION_RETRIES: usize = 3;

enum ResurrectionCommit {
    Restored,
    Skipped,
    Changed,
}

impl Client {
    /// Installs `hook` for `draft_id` only; it is removed when the guard drops.
    #[doc(hidden)]
    #[cfg(feature = "test-support")]
    pub fn install_resurrection_test_hook(
        &self,
        draft_id: DraftId,
        hook: ResurrectionTestHook,
    ) -> ResurrectionTestHookGuard {
        let mut hooks = RESURRECTION_TEST_HOOKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hooks.retain(|(installed, _)| *installed != draft_id);
        hooks.push((draft_id, hook));
        ResurrectionTestHookGuard { draft_id }
    }

    fn resurrect_expired_draft(&self, draft_id: DraftId) -> Result<(), Error> {
        for _ in 0..MAX_RESURRECTION_RETRIES {
            let draft = {
                let store = self.lock()?;
                let resurrected: bool = store.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_sync_resurrections WHERE old_draft_id=?)",
                    [draft_id.to_string()],
                    |row| row.get(0),
                )?;
                if resurrected || !is_dirty(&store.conn, draft_id)? {
                    return Ok(());
                }
                crate::load_compose_draft(&store.conn, "draft_id", &draft_id.to_string())?
            };
            let Some(draft) = draft else {
                return Ok(());
            };
            let mut replacements = Vec::with_capacity(draft.attachment_ids.len());
            for old in &draft.attachment_ids {
                let info = self.attachment_info(*old)?;
                match self.open_native_plaintext(*old) {
                    Ok(plaintext) => match self.prepare_attachment(
                        plaintext.path(),
                        &info.media_type,
                        &info.display_name,
                    ) {
                        Ok(new) => replacements.push(ResurrectionAttachment::Prepared {
                            old: *old,
                            new: new.attachment_id,
                        }),
                        Err(error) => {
                            cleanup_replacements(self, &replacements);
                            return Err(error);
                        }
                    },
                    Err(Error::InvalidMedia) => {
                        replacements.push(ResurrectionAttachment::Unavailable { old: *old, info })
                    }
                    Err(error) => {
                        cleanup_replacements(self, &replacements);
                        return Err(error);
                    }
                }
            }
            #[cfg(feature = "test-support")]
            {
                // Clone under the lock, then release it before running the hook.
                let hook = RESURRECTION_TEST_HOOKS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .find(|(installed, _)| *installed == draft_id)
                    .map(|(_, hook)| Arc::clone(hook));
                if let Some(hook) = hook {
                    hook(draft_id);
                }
            }
            let result = (|| {
                let mut store = self.lock()?;
                let vault_id = store.config.vault_id;
                let (epoch, key) = store
                    .active_epoch
                    .and_then(|epoch| {
                        store
                            .keys
                            .get(&epoch)
                            .and_then(|keys| keys.draft.clone())
                            .map(|key| (epoch, key))
                    })
                    .ok_or(Error::KeysUnavailable)?;
                let tx = store
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                let resurrected: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM draft_sync_resurrections WHERE old_draft_id=?)",
                    [draft_id.to_string()],
                    |row| row.get(0),
                )?;
                if resurrected || !is_dirty(&tx, draft_id)? {
                    return Ok(ResurrectionCommit::Skipped);
                }
                let Some(current) =
                    crate::load_compose_draft(&tx, "draft_id", &draft_id.to_string())?
                else {
                    return Ok(ResurrectionCommit::Skipped);
                };
                if current.revision != draft.revision
                    || current.attachment_ids != draft.attachment_ids
                {
                    return Ok(ResurrectionCommit::Changed);
                }
                let replacement_id = DraftId::new();
                let mut attachment_ids = Vec::with_capacity(replacements.len());
                for replacement in &replacements {
                    let (old, new, available) = match replacement {
                        ResurrectionAttachment::Prepared { old, new } => (*old, *new, true),
                        ResurrectionAttachment::Unavailable { old, info } => {
                            let new = AttachmentId::new();
                            let key = FileKey::generate().map_err(|_| Error::Crypto)?;
                            let key_bytes = key.with_encrypted_reference_bytes(|bytes| *bytes);
                            tx.execute("INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES(?,?,?,?,?,?,?,?,?,NULL)", params![new.to_string(), AttachmentState::PendingUpload.code(), info.media_type, info.display_name, i64::try_from(info.plaintext_bytes).map_err(|_| Error::Database)?, i64::try_from(info.ciphertext_bytes).map_err(|_| Error::Database)?, info.ciphertext_sha256, u32::from(crate::media::STREAM_VERSION), key_bytes.as_slice()])?;
                            attachment_retention::record_upload_retention(
                                &tx,
                                new,
                                crate::AttachmentRetentionClass::MessageMedia,
                                true,
                            )?;
                            (*old, new, false)
                        }
                    };
                    attachment_ids.push(new);
                    tx.execute("INSERT INTO draft_sync_resurrection_attachments(old_draft_id,old_attachment_id,new_attachment_id,available) VALUES(?,?,?,?)", params![draft_id.to_string(), old.to_string(), new.to_string(), i64::from(available)])?;
                }
                let replacement = ComposeDraft {
                    draft_id: replacement_id,
                    conversation_id: current.conversation_id,
                    text: current.text,
                    recipients: current.recipients,
                    attachment_ids,
                    route: current.route,
                    revision: 0,
                    group_name: current.group_name,
                };
                remove_terminal_draft(&tx, draft_id)?;
                tx.execute("INSERT INTO compose_drafts(draft_id,conversation_id,text,recipients,attachment_ids,route,revision,group_name,draft_only) VALUES(?,?,?,?,?,?,0,?,0)", params![replacement.draft_id.to_string(), replacement.conversation_id.to_string(), replacement.text, json_string(&replacement.recipients)?, json_string(&replacement.attachment_ids)?, route_json(&replacement.route)?, replacement.group_name])?;
                seal_pending(&tx, &replacement, true, vault_id, epoch, &key)?;
                tx.execute(
                    "UPDATE draft_sync SET notice='restored-after-expiry' WHERE draft_id=?",
                    [replacement.draft_id.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO draft_sync_resurrections(old_draft_id,new_draft_id) VALUES(?,?)",
                    params![draft_id.to_string(), replacement.draft_id.to_string()],
                )?;
                tx.commit()?;
                Ok(ResurrectionCommit::Restored)
            })();
            match result {
                Ok(ResurrectionCommit::Restored) => {
                    for old in draft.attachment_ids {
                        let _ = self.discard_unreferenced_attachment(old);
                    }
                    return Ok(());
                }
                Ok(ResurrectionCommit::Skipped) => {
                    cleanup_replacements(self, &replacements);
                    return Ok(());
                }
                Ok(ResurrectionCommit::Changed) => cleanup_replacements(self, &replacements),
                Err(error) => {
                    cleanup_replacements(self, &replacements);
                    return Err(error);
                }
            }
        }
        Err(Error::Conflict)
    }
}

fn cleanup_replacements(client: &Client, replacements: &[ResurrectionAttachment]) {
    for replacement in replacements {
        if let ResurrectionAttachment::Prepared { new, .. } = replacement {
            let _ = client.discard_unreferenced_attachment(*new);
        }
    }
}

fn json_string<T: Serialize + ?Sized>(value: &T) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Database)
}

fn route_json(route: &Option<GatewayRoute>) -> Result<Option<String>, Error> {
    route.as_ref().map(json_string).transpose()
}

fn revision_i64(revision: u64) -> Result<i64, Error> {
    i64::try_from(revision).map_err(|_| Error::Database)
}

fn terminal_code(reason: DraftTerminalReasonCore) -> &'static str {
    match reason {
        DraftTerminalReasonCore::Sent => "sent",
        DraftTerminalReasonCore::Discarded => "discarded",
        DraftTerminalReasonCore::Expired => "expired",
    }
}
fn transfer_code(direction: DraftTransferDirection) -> &'static str {
    match direction {
        DraftTransferDirection::Upload => "upload",
        DraftTransferDirection::Download => "download",
    }
}
fn state_from_code(code: &str) -> DraftSyncState {
    match code {
        "saved_local" => DraftSyncState::SavedLocal,
        "syncing" => DraftSyncState::Syncing,
        "review_pending" => DraftSyncState::Syncing,
        "synced" => DraftSyncState::Synced,
        "paused" => DraftSyncState::Paused,
        "failed" => DraftSyncState::Failed,
        _ => DraftSyncState::LocalOnly,
    }
}
fn notice_from_code(code: &str) -> Option<DraftNotice> {
    match code {
        "restored-after-expiry" => Some(DraftNotice::RestoredAfterExpiry),
        "kept-after-sent" => Some(DraftNotice::KeptAfterSent),
        "updated-from-other-device" => Some(DraftNotice::UpdatedFromOtherDevice),
        _ => None,
    }
}

pub(crate) fn record_local_save(
    conn: &Connection,
    previous: &ComposeDraft,
    mut next: ComposeDraft,
    vault_id: VaultId,
    epoch: u32,
    key: &PurposeKey,
) -> Result<ComposeDraft, Error> {
    let authored = previous.text != next.text
        || previous.recipients != next.recipients
        || previous.attachment_ids != next.attachment_ids;
    if is_retired_draft(conn, next.draft_id)? {
        if !authored {
            return Ok(next);
        }
        let retired_id = next.draft_id;
        next.draft_id = DraftId::new();
        conn.execute(
            "UPDATE compose_drafts SET draft_id=? WHERE draft_id=?",
            params![next.draft_id.to_string(), retired_id.to_string()],
        )?;
        conn.execute(
            "UPDATE compose_draft_redirects SET target_draft_id=? WHERE target_draft_id=?",
            params![next.draft_id.to_string(), retired_id.to_string()],
        )?;
    }
    // Compose validation deliberately permits a host to save before media preparation finishes.
    // A changed draft must still invalidate an older pending snapshot, even though it cannot yet
    // be sealed for upload without every descriptor.
    if next
        .attachment_ids
        .iter()
        .map(|id| attachment_row(conn, *id))
        .collect::<Result<Vec<_>, Error>>()?
        .iter()
        .any(Option::is_none)
    {
        conn.execute(
            "INSERT INTO draft_sync(draft_id,authored_dirty,state) VALUES(?,?,?) ON CONFLICT(draft_id) DO UPDATE SET pending_revision_id=NULL,pending_sealed_record=NULL,pending_local_revision=NULL,resolves_json=NULL,authored_dirty=CASE WHEN excluded.authored_dirty=1 THEN 1 ELSE draft_sync.authored_dirty END,state=CASE WHEN draft_sync.state='review_pending' THEN draft_sync.state WHEN excluded.authored_dirty=1 THEN 'saved_local' ELSE draft_sync.state END",
            params![next.draft_id.to_string(), i64::from(authored), "saved_local"],
        )?;
        return Ok(next);
    }
    seal_pending(conn, &next, authored, vault_id, epoch, key)?;
    Ok(next)
}

/// Seals `draft` as the pending revision. `authored` marks the draft dirty until a push with
/// this content is accepted; a non-authored save only changes route or recipients metadata.
fn seal_pending(
    conn: &Connection,
    draft: &ComposeDraft,
    authored: bool,
    vault_id: VaultId,
    epoch: u32,
    key: &PurposeKey,
) -> Result<(), Error> {
    let supported: i64 = conn
        .query_row(
            "SELECT supported FROM draft_sync_meta WHERE id=1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(1);
    let revision_id = Uuid::new_v4();
    let attachments = draft
        .attachment_ids
        .iter()
        .map(|id| {
            let row = attachment_row(conn, *id)?.ok_or(Error::NotFound)?;
            Ok(DraftRecordAttachmentV1 {
                attachment_id: *id,
                media_type: row.media_type,
                display_name: row.display_name,
                plaintext_bytes: row.plaintext_bytes,
                ciphertext_bytes: row.ciphertext_bytes,
                ciphertext_sha256: row.ciphertext_sha256,
                stream_version: u32::from(crate::media::STREAM_VERSION),
                file_key: row.file_key.to_vec(),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let record = DraftRecordV1 {
        version: 1,
        draft_id: draft.draft_id,
        revision_id,
        text: draft.text.clone(),
        recipients: draft.recipients.clone(),
        route: draft.route.clone(),
        attachments,
        authored_at_ms: now_ms(),
        group_name: draft.group_name.clone(),
    };
    let plaintext = Zeroizing::new(serde_json::to_vec(&record).map_err(|_| Error::Database)?);
    let sealed = encrypt(
        key,
        &draft_aad(vault_id, draft.draft_id, revision_id),
        &plaintext,
    )
    .map_err(|_| Error::Crypto)?;
    let mut sealed_record = Vec::with_capacity(4 + 24 + sealed.ciphertext.len());
    sealed_record.extend_from_slice(&epoch.to_be_bytes());
    sealed_record.extend_from_slice(&crate::seal_frame(&sealed));
    conn.execute(
        "INSERT INTO draft_sync(draft_id,pending_revision_id,pending_sealed_record,authored_dirty,pending_local_revision,state) VALUES(?,?,?,?,?,?) ON CONFLICT(draft_id) DO UPDATE SET pending_revision_id=excluded.pending_revision_id,pending_sealed_record=excluded.pending_sealed_record,authored_dirty=CASE WHEN excluded.authored_dirty=1 THEN 1 ELSE draft_sync.authored_dirty END,pending_local_revision=excluded.pending_local_revision,state=CASE WHEN draft_sync.state='review_pending' THEN draft_sync.state ELSE excluded.state END",
        params![
            draft.draft_id.to_string(),
            revision_id.to_string(),
            sealed_record,
            i64::from(authored),
            revision_i64(draft.revision)?,
            if supported != 0 { "syncing" } else { "paused" }
        ],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO draft_sync_revisions(draft_id,revision_id,local_revision) VALUES(?,?,?)",
        params![draft.draft_id.to_string(), revision_id.to_string(), revision_i64(draft.revision)?],
    )?;
    Ok(())
}

fn draft_aad(vault_id: VaultId, draft_id: DraftId, revision_id: Uuid) -> Vec<u8> {
    let mut aad = Vec::with_capacity(16 * 3 + 16);
    aad.extend_from_slice(b"peppy.draft.v1\0");
    aad.extend_from_slice(vault_id.0.as_bytes());
    aad.extend_from_slice(draft_id.0.as_bytes());
    aad.extend_from_slice(revision_id.as_bytes());
    aad
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| {
            i64::try_from(value.as_millis()).unwrap_or(i64::MAX)
        })
}

fn open_record(
    store: &Store,
    draft_id: DraftId,
    revision_id: Uuid,
    sealed: &[u8],
) -> Result<DraftRecordV1, Error> {
    let (epoch, frame) = sealed.split_at_checked(4).ok_or(Error::Crypto)?;
    let epoch = u32::from_be_bytes(epoch.try_into().map_err(|_| Error::Crypto)?);
    let key = store
        .keys
        .get(&epoch)
        .and_then(|keys| keys.draft.as_ref())
        .ok_or(Error::KeysUnavailable)?;
    let envelope = crate::open_frame(frame).ok_or(Error::Crypto)?;
    let plaintext = Zeroizing::new(
        decrypt(
            key,
            &draft_aad(store.config.vault_id, draft_id, revision_id),
            &envelope,
        )
        .map_err(|_| Error::Crypto)?,
    );
    let record: DraftRecordV1 = serde_json::from_slice(&plaintext).map_err(|_| Error::Crypto)?;
    if record.version != 1 || record.draft_id != draft_id || record.revision_id != revision_id {
        return Err(Error::Crypto);
    }
    Ok(record)
}

fn install_remote_attachments(conn: &Connection, record: &DraftRecordV1) -> Result<(), Error> {
    let mut seen = std::collections::HashSet::new();
    for attachment in &record.attachments {
        if !seen.insert(attachment.attachment_id) {
            return Err(Error::Crypto);
        }
        let key: [u8; 32] = attachment
            .file_key
            .as_slice()
            .try_into()
            .map_err(|_| Error::Crypto)?;
        let existing: Option<AttachmentDescriptorRow> = conn
            .query_row(
                "SELECT media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key FROM attachments WHERE attachment_id=?",
                [attachment.attachment_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
            )
            .optional()?;
        let plaintext_bytes =
            i64::try_from(attachment.plaintext_bytes).map_err(|_| Error::Crypto)?;
        let ciphertext_bytes =
            i64::try_from(attachment.ciphertext_bytes).map_err(|_| Error::Crypto)?;
        let stream_version = i64::from(attachment.stream_version);
        if let Some(existing) = existing {
            if existing
                != (
                    attachment.media_type.clone(),
                    attachment.display_name.clone(),
                    plaintext_bytes,
                    ciphertext_bytes,
                    attachment.ciphertext_sha256.clone(),
                    stream_version,
                    key.to_vec(),
                )
            {
                return Err(Error::Crypto);
            }
            continue;
        }
        conn.execute(
            "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(attachment_id) DO NOTHING",
            params![
                attachment.attachment_id.to_string(),
                AttachmentState::PendingDownload.code(),
                attachment.media_type,
                attachment.display_name,
                plaintext_bytes,
                ciphertext_bytes,
                attachment.ciphertext_sha256,
                stream_version,
                key.as_slice(),
                attachment.attachment_id.to_string()
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SendIntentSnapshot;
    use crate::MessageId;

    #[test]
    fn legacy_send_intent_snapshot_defaults_to_single_part_send() {
        let snapshot = serde_json::json!({
            "conversation_id": uuid::Uuid::new_v4(),
            "text": "caption",
            "recipients": ["+15555550100"],
            "attachment_ids": [],
            "route": null,
        });
        let parsed: SendIntentSnapshot = serde_json::from_value(snapshot).unwrap();
        assert!(parsed.parts.is_none());
    }

    #[test]
    fn send_intent_snapshot_without_reply_to_decodes_as_not_a_reply() {
        let snapshot = serde_json::json!({
            "conversation_id": uuid::Uuid::new_v4(),
            "text": "plain",
            "recipients": ["+15555550100"],
            "attachment_ids": [],
            "route": null,
        });
        let parsed: SendIntentSnapshot = serde_json::from_value(snapshot).unwrap();
        assert!(parsed.reply_to.is_none());
        let encoded = serde_json::to_value(&parsed).unwrap();
        assert!(encoded.get("reply_to").is_none());
    }

    #[test]
    fn send_intent_snapshot_round_trips_reply_to() {
        let target = MessageId::new();
        let snapshot = serde_json::json!({
            "conversation_id": uuid::Uuid::new_v4(),
            "text": "reply",
            "recipients": ["+15555550100"],
            "attachment_ids": [],
            "route": null,
            "reply_to": target,
        });
        let parsed: SendIntentSnapshot = serde_json::from_value(snapshot).unwrap();
        assert_eq!(parsed.reply_to, Some(target));
        let decoded: SendIntentSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&parsed).unwrap()).unwrap();
        assert_eq!(decoded.reply_to, Some(target));
    }

    #[test]
    fn begin_draft_send_for_group_with_reply_refuses_stale_revision_and_withdrawn_group() {
        use crate::{
            Client, ClientConfig, ComposeDraftUpdate, DatabaseKey, DeviceId, Error, GatewayRoute,
            GroupDraftSend, KeyProfile, VaultId, derive_root_key,
        };
        use peppy_crypto::create_vault_check_header;
        use rusqlite::params;

        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let device_id = DeviceId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("draft-sync-group-gate.db"),
                vault_id,
                device_id,
            },
            DatabaseKey::new(&[88; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();

        let draft = client
            .save_new_compose_draft(ComposeDraftUpdate {
                text: "hello".into(),
                recipients: vec!["+15555550101".into(), "+15555550102".into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: device_id,
                    subscription_id: "sim-1".into(),
                }),
                group_name: None,
            })
            .unwrap();
        let conversation_id = draft.conversation_id;
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES(?,?,?,'live',1,'digest',1000,'1:1:1',1000,1000)",
                    params![
                        conversation_id.to_string(),
                        "google-draft-sync",
                        device_id.to_string()
                    ],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_group_meta(conversation_id,name,name_logical_revision,name_writer_device_id,members_logical_revision,members_writer_device_id,member_revision,observed_at_ms,source) VALUES(?,NULL,0,'',1,?,1,1000,'rcs')",
                    params![conversation_id.to_string(), device_id.to_string()],
                )
                .unwrap();
            for member in ["+15555550101", "+15555550102"] {
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                        params![conversation_id.to_string(), member],
                    )
                    .unwrap();
            }
            store
                .conn
                .execute(
                    "UPDATE draft_sync SET accepted_revision_id=?,pending_revision_id=NULL,authored_dirty=0 WHERE draft_id=?",
                    params![uuid::Uuid::new_v4().to_string(), draft.draft_id.to_string()],
                )
                .unwrap();
        }

        let stale_result = client.begin_draft_send_for_group_with_reply(
            draft.draft_id,
            draft.revision,
            None,
            Some(GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(2),
                group_create_confirm_duplicate: false,
            }),
            None,
        );
        assert!(matches!(stale_result, Err(Error::GroupMembersChanged)));

        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE rcs_group_mapping SET state='withdrawn' WHERE conversation_id=?",
                params![conversation_id.to_string()],
            )
            .unwrap();
        let withdrawn_result = client.begin_draft_send_for_group_with_reply(
            draft.draft_id,
            draft.revision,
            None,
            Some(GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(1),
                group_create_confirm_duplicate: false,
            }),
            None,
        );
        assert!(matches!(
            withdrawn_result,
            Err(Error::InvalidRequest("group withdrawn"))
        ));

        let intent_count: i64 = client
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT COUNT(*) FROM draft_send_intents WHERE draft_id=?",
                params![draft.draft_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(intent_count, 0);
    }
}
