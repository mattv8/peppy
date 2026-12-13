//! Authoritative projection of compactable state from a server compaction snapshot.
//!
//! Legacy snapshots (no server compaction generation) only merge history monotonically. A
//! compaction snapshot is different: the server has dropped superseded records and purged
//! expired terminal tombstones, so a merge would leave a removed contact or notification
//! visible forever on a device that was offline when the tombstone existed. For such a
//! generation:
//!
//! 1. `drain_snapshot` records the cursor of every retained record that carries compaction
//!    metadata (`projection_retained`), including records that were already journaled.
//! 2. Once the drain finishes, `advance` decrypts those journaled records in bounded,
//!    resumable batches and reduces them into generation-keyed stage tables with the same
//!    semantic gates as live apply: contact revision and book generation, notification source
//!    sequence plus lifetime tombstones, and LWW app-filter and notification-preference state.
//!    Edit
//!    requests/results, dismissals and commands are never staged and get no effects here.
//! 3. When every retained record is staged, `promote` reconciles remote-owned rows against the
//!    stage inside the caller's transaction: rows absent from the stage are removed and staged
//!    rows merge through the same gates. Books owned by this device, own-source
//!    notifications, contact sources, the edit ledger/permits and unsent filter writes are
//!    never touched, so the owner can still rescan its OS provider.
//! 4. Journal rows at or below the snapshot high-water that carry compaction metadata but are
//!    not retained are suppressed (`duplicate` / `snapshot_superseded`) instead of applied, so
//!    a pending pre-snapshot record cannot resurrect removed state. Authenticated contact rows
//!    wait for promotion, then apply when their producer-owned live revision is newer than the
//!    retained projection. Non-compactable records (messages, statuses, commands) are unaffected.
//!
//! Header-free (legacy) records predate compaction metadata, so the server can neither
//! compact them by identity nor are they staged: their payloads are never decrypted here,
//! because an old epoch that is no longer unlocked must not newly fail a projection. Instead
//! `drain_snapshot` records their plaintext header provenance (`projection_legacy_retained`:
//! cursor, producer device and sequence) when the journal holds the identical wire at that
//! cursor, whatever its status. Promotion keeps the live notification, app-filter or conversation
//! pin or conversation-tone row that this provenance still produces, provided the journal row was
//! applied by promotion (live apply may run between drain and promotion), instead of deleting it as absent; staged
//! authenticated writes and tombstones still override it through the usual gates. A
//! header-free record still pending at promotion produced no state and applies live after it.
//!
//! Until promotion the apply ceiling stays at the snapshot high-water, so nothing newer can be
//! applied and then erased. Nothing visible is cleared before promotion. A retained record that
//! cannot be authenticated or fails payload validation fails the projection: live state stays
//! as it was and the reason is reported by `Client::snapshot_projection_status`. Records that
//! validate but are not authorized (a foreign device claiming a book) are ignored exactly as
//! live apply ignores them by quarantine.
use crate::{
    AppFilter, Client, Ctx, Cursor, EnvelopePurpose, Error, MAX_SNAPSHOT_PAGE_BYTES,
    NotificationTarget, NotificationWire, Opened, PrivatePayload, add_column_if_missing,
    contact_book_deletion, contact_media, contacts, conversation_folders, conversation_nicknames,
    conversation_pinning, conversation_tones, notification_preferences, notifications,
    open_payload, parse_wire, rcs_receive, take_within_budget, to_i64,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

/// Stage rows removed per maintenance step.
const GC_BATCH: i64 = 2_000;
/// Rows read per page while promoting (photo holders, filters).
const PROMOTE_PAGE: i64 = 256;
/// Journal reason for compactable rows the authoritative snapshot proved superseded.
pub(crate) const SUPERSEDED_REASON: &str = "snapshot_superseded";
/// Load-bearing literal shared with the eligible-journal partial index. It isolates both RCS
/// and compactable contact records imported by an authoritative snapshot.
pub(crate) const RCS_ISOLATED_REASON: &str = "snapshot_rcs_isolated";
const SNAPSHOT_IMPORT_ORIGIN_PREFIX: &str = "snapshot_import_origin:";
const SNAPSHOT_IMPORT_OBSERVED_PREFIX: &str = "snapshot_import_observed:";
const SNAPSHOT_ORIGIN_GC_POSITION: &str = "snapshot_origin_gc_position";
const SNAPSHOT_IMPORT_ORIGIN_UPPER_BOUND: &str = "snapshot_import_origin;";

/// Metadata latch: this device's contact/notification projection must be rebuilt from an
/// authoritative compaction snapshot. Value is the reason (`upgrade` or `requested`).
pub(crate) const REPAIR_LATCH: &str = "contact_repair_required";
/// Failure reason of an in-flight projection that drained before legacy provenance existed.
const LEGACY_PROVENANCE_MISSING: &str = "legacy_provenance_missing";

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    // An existing database gaining these tables predates authoritative projection: latch one
    // repair so native fetches a snapshot instead of republishing every owned contact.
    // Fresh databases have no `metadata` table yet and need no repair.
    let table_exists = |name: &str| -> Result<bool, Error> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
            [name],
            |r| r.get(0),
        )?)
    };
    let upgrading = table_exists("metadata")? && !table_exists("projection_generations")?;
    // A projection schema without legacy provenance may hold a generation that drained under
    // code that dropped header-free records; promoting it would delete their current state.
    let provenance_missing =
        table_exists("projection_generations")? && !table_exists("projection_legacy_retained")?;
    conn.execute_batch(
        "\
CREATE TABLE IF NOT EXISTS projection_generations(generation INTEGER PRIMARY KEY, high_water INTEGER NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('draining','staging','promoted','failed','superseded')),
  progress INTEGER NOT NULL DEFAULT 0, reason TEXT);
CREATE TABLE IF NOT EXISTS projection_retained(generation INTEGER NOT NULL, cursor INTEGER NOT NULL, PRIMARY KEY(generation,cursor));
CREATE TABLE IF NOT EXISTS projection_books(generation INTEGER NOT NULL, book_id TEXT NOT NULL, owner_device_id TEXT NOT NULL,
  book_generation INTEGER NOT NULL, state TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(generation,book_id));
CREATE TABLE IF NOT EXISTS projection_contacts(generation INTEGER NOT NULL, book_id TEXT NOT NULL, contact_id TEXT NOT NULL,
  revision INTEGER NOT NULL, body TEXT NOT NULL, deleted_at INTEGER, PRIMARY KEY(generation,book_id,contact_id));
CREATE TABLE IF NOT EXISTS projection_notifications(generation INTEGER NOT NULL, source_device_id TEXT NOT NULL,
  notification_key TEXT NOT NULL, lifetime TEXT NOT NULL, instance TEXT NOT NULL, package_name TEXT NOT NULL,
  app_name TEXT NOT NULL, app_icon_png_base64 TEXT, title TEXT NOT NULL, text TEXT NOT NULL, category TEXT, posted_at INTEGER NOT NULL,
  dismissible INTEGER NOT NULL, removed INTEGER NOT NULL, source_sequence INTEGER NOT NULL,
  PRIMARY KEY(generation,source_device_id,notification_key));
CREATE TABLE IF NOT EXISTS projection_tombstones(generation INTEGER NOT NULL, source_device_id TEXT NOT NULL,
  notification_key TEXT NOT NULL, lifetime TEXT NOT NULL, source_sequence INTEGER NOT NULL,
  PRIMARY KEY(generation,source_device_id,notification_key,lifetime));
CREATE TABLE IF NOT EXISTS projection_filters(generation INTEGER NOT NULL, source_device_id TEXT NOT NULL,
  package_name TEXT NOT NULL, app_name TEXT NOT NULL, muted INTEGER NOT NULL, source_sequence INTEGER NOT NULL,
  producer_device_id TEXT NOT NULL, logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL,
  PRIMARY KEY(generation,source_device_id,package_name));
CREATE TABLE IF NOT EXISTS projection_conversation_pins(generation INTEGER NOT NULL, conversation_id TEXT NOT NULL,
   pinned INTEGER NOT NULL, source_sequence INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
   logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL, PRIMARY KEY(generation,conversation_id));
CREATE TABLE IF NOT EXISTS projection_conversation_nicknames(generation INTEGER NOT NULL, conversation_id TEXT NOT NULL,
   nickname TEXT, source_sequence INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
   logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL, PRIMARY KEY(generation,conversation_id));
CREATE TABLE IF NOT EXISTS projection_conversation_folders(generation INTEGER NOT NULL, conversation_id TEXT NOT NULL,
    folder TEXT NOT NULL, archived_through_ms INTEGER, source_sequence INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
    logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL, PRIMARY KEY(generation,conversation_id));
CREATE TABLE IF NOT EXISTS projection_sender_blocklists(generation INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
     numbers TEXT NOT NULL, can_unblock INTEGER NOT NULL, logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL,
     source_sequence INTEGER NOT NULL, PRIMARY KEY(generation,producer_device_id));
CREATE TABLE IF NOT EXISTS projection_sender_unblock_requests(generation INTEGER NOT NULL, request_id TEXT NOT NULL,
     conversation_id TEXT NOT NULL, target_device_id TEXT NOT NULL, numbers TEXT NOT NULL, status TEXT NOT NULL,
     created_at_ms INTEGER NOT NULL, PRIMARY KEY(generation,request_id));
CREATE TABLE IF NOT EXISTS projection_conversation_tones(generation INTEGER NOT NULL, seed TEXT NOT NULL,
    palette_index INTEGER, source_sequence INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
    logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL, PRIMARY KEY(generation,seed));
CREATE TABLE IF NOT EXISTS projection_notification_preferences(generation INTEGER PRIMARY KEY,
    message_banners INTEGER NOT NULL, mirrored_banners INTEGER NOT NULL, preview TEXT NOT NULL,
    mute_with_heads INTEGER NOT NULL, show_source INTEGER NOT NULL DEFAULT 0, source_sequence INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
    logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS projection_rcs_message_status(generation INTEGER NOT NULL, message_id TEXT NOT NULL,
    status_rank INTEGER NOT NULL CHECK(status_rank BETWEEN 0 AND 5), rcs_reported INTEGER NOT NULL CHECK(rcs_reported IN (0,1)), PRIMARY KEY(generation,message_id));
CREATE TABLE IF NOT EXISTS projection_rcs_conversation_metadata(generation INTEGER NOT NULL, conversation_id TEXT NOT NULL,
    rcs_encryption INTEGER CHECK(rcs_encryption IN (0,1)), rcs_history_gap INTEGER NOT NULL CHECK(rcs_history_gap IN (0,1)),
    logical_revision INTEGER NOT NULL, writer_device_id TEXT NOT NULL, producer_device_id TEXT NOT NULL,
    source_sequence INTEGER NOT NULL, PRIMARY KEY(generation,conversation_id));
CREATE TABLE IF NOT EXISTS projection_deleted_books(generation INTEGER NOT NULL, book_id TEXT NOT NULL,
    owner_device_id TEXT NOT NULL, book_generation INTEGER NOT NULL, deleted_at_ms INTEGER NOT NULL,
    PRIMARY KEY(generation,book_id,owner_device_id));
CREATE TABLE IF NOT EXISTS projection_deleted_members(generation INTEGER NOT NULL, book_id TEXT NOT NULL, contact_id TEXT NOT NULL,
    owner_device_id TEXT NOT NULL, book_generation INTEGER NOT NULL, PRIMARY KEY(generation,book_id,contact_id,owner_device_id));
CREATE TABLE IF NOT EXISTS projection_covered_contacts(generation INTEGER NOT NULL, book_id TEXT NOT NULL, contact_id TEXT NOT NULL,
    owner_device_id TEXT NOT NULL, book_generation INTEGER NOT NULL, PRIMARY KEY(generation,book_id,contact_id));
",
    )?;
    add_column_if_missing(conn, "projection_contacts", "publication_owner TEXT")?;
    add_column_if_missing(conn, "projection_generations", "remaining INTEGER")?;
    add_column_if_missing(
        conn,
        "projection_rcs_conversation_metadata",
        "exact_conversation_id INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(
        conn,
        "projection_contacts",
        "publication_generation INTEGER",
    )?;
    // Legacy staged rows keep an unknown generation (NULL). A stage holding one is restarted below.
    if table_exists("contact_books")? {
        conn.execute(
            "UPDATE projection_contacts SET publication_owner=COALESCE((SELECT owner_device_id FROM projection_books b WHERE b.generation=projection_contacts.generation AND b.book_id=projection_contacts.book_id),(SELECT owner_device_id FROM contact_books b WHERE b.id=projection_contacts.book_id)) WHERE publication_owner IS NULL",
            [],
        )?;
    }
    add_column_if_missing(
        conn,
        "projection_notification_preferences",
        "show_source INTEGER NOT NULL DEFAULT 0",
    )?;
    // One transaction, so a crash cannot create the table without invalidating its
    // predecessors (or the reverse).
    let tx = conn.unchecked_transaction()?;
    if provenance_missing {
        let invalidated = tx.execute(
            "UPDATE projection_generations SET state='failed',reason=? WHERE state IN ('draining','staging')",
            [LEGACY_PROVENANCE_MISSING],
        )?;
        if invalidated > 0 {
            tx.execute(
                "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,'upgrade')",
                [REPAIR_LATCH],
            )?;
        }
    }
    // A stage holding a legacy staged contact has no generation to judge its deletions by, so it
    // restarts through the same repair latch as a stage that predates provenance.
    let legacy_stages_restart = tx.execute(
        "UPDATE projection_generations SET state='failed',reason=? WHERE state IN ('draining','staging') AND EXISTS(SELECT 1 FROM projection_contacts c WHERE c.generation=projection_generations.generation AND c.publication_generation IS NULL)",
        [LEGACY_PROVENANCE_MISSING],
    )?;
    if legacy_stages_restart > 0 {
        tx.execute(
            "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,'upgrade')",
            [REPAIR_LATCH],
        )?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS projection_legacy_retained(generation INTEGER NOT NULL, producer_device_id TEXT NOT NULL,
  producer_sequence INTEGER NOT NULL, cursor INTEGER NOT NULL, PRIMARY KEY(generation,producer_device_id,producer_sequence,cursor));",
    )?;
    tx.commit()?;
    if upgrading {
        conn.execute(
            "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,'upgrade')",
            [REPAIR_LATCH],
        )?;
    }
    Ok(())
}

/// Public view of the newest authoritative projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotProjectionState {
    /// Snapshot records are still moving into the journal.
    Draining,
    /// Retained records are being authenticated and staged; live state is unchanged.
    Staging,
    /// The snapshot replaced remote compactable state.
    Promoted,
    /// Not promoted; live state was left as it was. See `reason`.
    Failed,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotProjectionStatus {
    pub generation: u64,
    pub high_water: Cursor,
    pub state: SnapshotProjectionState,
    /// Why a projection failed: a quarantine reason code, `keys_unavailable`,
    /// `stale_snapshot`, `missing_record` or `legacy_provenance_missing` (drained before an
    /// upgrade; fetch a fresh snapshot).
    pub reason: Option<String>,
}

impl Client {
    /// Whether local contact/notification projection state needs an authoritative rebuild.
    /// While true, native sync should fetch a compaction snapshot (`begin_snapshot_with_compaction`)
    /// rather than republish owned data; the latch clears only when such a snapshot promotes.
    pub fn contact_repair_required(&self) -> Result<bool, Error> {
        Ok(crate::get_meta(&self.lock()?.conn, REPAIR_LATCH)?.is_some())
    }

    /// Reports local projection damage (e.g. an integrity warning) and latches a repair. An
    /// existing reason is kept. Live state is not cleared; the next promotion replaces it.
    pub fn request_contact_repair(&self) -> Result<(), Error> {
        self.lock()?.conn.execute(
            "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,'requested')",
            [REPAIR_LATCH],
        )?;
        Ok(())
    }

    /// The newest compaction-snapshot projection, if any. `Failed` means the snapshot did not
    /// become authoritative (e.g. a retained record could not be authenticated, or an older
    /// key epoch is not unlocked); fetch a new snapshot after resolving the reason.
    pub fn snapshot_projection_status(&self) -> Result<Option<SnapshotProjectionStatus>, Error> {
        let s = self.lock()?;
        let row: Option<(i64, i64, String, Option<String>)> = s
            .conn
            .query_row(
                "SELECT generation,high_water,state,reason FROM projection_generations WHERE state!='superseded' ORDER BY generation DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((generation, high_water, state, reason)) = row else {
            return Ok(None);
        };
        let u = |v: i64| u64::try_from(v).map_err(|_| Error::Database);
        Ok(Some(SnapshotProjectionStatus {
            generation: u(generation)?,
            high_water: Cursor(u(high_water)?),
            state: match state.as_str() {
                "draining" => SnapshotProjectionState::Draining,
                "staging" => SnapshotProjectionState::Staging,
                "promoted" => SnapshotProjectionState::Promoted,
                "failed" => SnapshotProjectionState::Failed,
                _ => return Err(Error::Database),
            },
            reason,
        }))
    }
}

fn compactable(wire: &[u8]) -> bool {
    parse_wire(wire).is_some_and(|e| {
        e.compaction.is_some()
            && !e
                .origin_tag
                .as_ref()
                .is_some_and(peppy_protocol::is_publisher_pin_origin_tag)
    })
}

/// `finish_snapshot` hook (same transaction). A newly published generation makes every older
/// unpromoted projection unpromotable; a compaction generation starts its own projection.
pub(crate) fn on_publish(
    conn: &Connection,
    generation: i64,
    high_water: i64,
    authoritative: bool,
    records: i64,
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM metadata WHERE k IN (SELECT 'projection_rcs_metadata_restage:' || generation FROM projection_generations WHERE state IN ('draining','staging','failed'))",
        [],
    )?;
    conn.execute(
        "UPDATE projection_generations SET state='superseded' WHERE state IN ('draining','staging','failed')",
        [],
    )?;
    if authoritative {
        // A zero-record compaction snapshot has nothing to drain: every remote compactable
        // row is gone, which promotion applies on the next `apply_pending`.
        conn.execute(
            "INSERT INTO projection_generations(generation,high_water,state,remaining) VALUES(?,?,?,?)",
            params![
                generation,
                high_water,
                if records == 0 { "staging" } else { "draining" },
                0_i64
            ],
        )?;
    } else {
        crate::attachment_retention::record_nonprojected_restore_generation(
            conn,
            u64::try_from(generation).map_err(|_| Error::Database)?,
        )?;
    }
    Ok(())
}

/// Whether `drain_snapshot` must record retained cursors for this generation.
pub(crate) fn is_draining(conn: &Connection, generation: i64) -> Result<bool, Error> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM projection_generations WHERE generation=? AND state='draining'",
            params![generation],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Records a drained snapshot cursor when it carries compaction metadata. A header-free event
/// is never staged; only its header provenance is recorded, when the journal holds exactly this
/// wire at this cursor. Promotion honours it only if that journal row was applied by then, so
/// it keeps just the state this device itself produced from it. Unparseable, command and
/// overflowing records record nothing.
pub(crate) fn retain(
    conn: &Connection,
    generation: i64,
    cursor: i64,
    wire: &[u8],
) -> Result<(), Error> {
    let Some(envelope) = parse_wire(wire) else {
        return Ok(());
    };
    if envelope
        .origin_tag
        .as_ref()
        .is_some_and(peppy_protocol::is_publisher_pin_origin_tag)
    {
        return Ok(());
    }
    if envelope.compaction.is_some() {
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO projection_retained(generation,cursor) VALUES(?,?)",
            params![generation, cursor],
        )?;
        if inserted > 0 {
            conn.execute(
                "UPDATE projection_generations SET remaining=remaining+1 WHERE generation=? AND state='draining'",
                params![generation],
            )?;
        }
        return Ok(());
    }
    if envelope.purpose != EnvelopePurpose::Event {
        return Ok(());
    }
    let Ok(sequence) = i64::try_from(envelope.producer_sequence.0) else {
        return Ok(());
    };
    let journaled: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM journal WHERE cursor=? AND wire=?)",
        params![cursor, wire],
        |r| r.get(0),
    )?;
    if journaled {
        conn.execute(
            "INSERT OR IGNORE INTO projection_legacy_retained(generation,producer_device_id,producer_sequence,cursor) VALUES(?,?,?,?)",
            params![generation, envelope.producer_device_id.to_string(), sequence, cursor],
        )?;
    }
    Ok(())
}

fn origin_key(cursor: i64) -> String {
    format!("{SNAPSHOT_IMPORT_ORIGIN_PREFIX}{cursor}")
}

fn observed_key(cursor: i64) -> String {
    format!("{SNAPSHOT_IMPORT_OBSERVED_PREFIX}{cursor}")
}

pub(crate) fn record_snapshot_import_origin(
    conn: &Connection,
    generation: i64,
    cursor: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,?)",
        params![origin_key(cursor), generation],
    )?;
    Ok(())
}

/// Requeue the ordinary folder event and request a fresh projection atomically.
pub(crate) fn recover_folder_event(conn: &Connection, cursor: i64) -> Result<(), Error> {
    conn.execute_batch("SAVEPOINT recover_folder_event")?;
    let result = (|| -> Result<(), Error> {
        conn.execute(
            "UPDATE journal SET status='pending',reason=NULL,historical=1 WHERE cursor=? AND status='quarantined' AND reason='invalid_payload'",
            [cursor],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO metadata(k,v) SELECT ?,'upgrade' WHERE EXISTS (SELECT 1 FROM (SELECT high_water,progress,state,reason FROM projection_generations WHERE state!='superseded' ORDER BY generation DESC LIMIT 1) WHERE state='failed' AND reason='invalid_payload' AND progress<? AND high_water>=?)",
            params![REPAIR_LATCH, cursor, cursor],
        )?;
        Ok(())
    })();
    if result.is_err() {
        conn.execute_batch("ROLLBACK TO recover_folder_event; RELEASE recover_folder_event")?;
    } else {
        conn.execute_batch("RELEASE recover_folder_event")?;
    }
    result
}

/// A recovered legacy record is not proof of a snapshot's retained membership.
pub(crate) fn recover_legacy_rcs_status(conn: &Connection, cursor: i64) -> Result<(), Error> {
    let latest: Option<(i64, i64, i64, String, Option<String>)> = conn
        .query_row(
            "SELECT generation,high_water,progress,state,reason FROM projection_generations WHERE state!='superseded' ORDER BY generation DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    if let Some((generation, high_water, progress, state, reason)) = latest
        && cursor <= high_water
    {
        if state != "failed" || reason.as_deref() != Some("invalid_payload") || cursor <= progress {
            return Ok(());
        }
        conn.execute_batch("SAVEPOINT recover_legacy_rcs")?;
        let result = (|| -> Result<(), Error> {
            record_snapshot_import_origin(conn, generation, cursor)?;
            conn.execute(
                "UPDATE journal SET status='pending',reason=?,historical=1 WHERE cursor=? AND status='quarantined' AND reason='invalid_payload'",
                params![RCS_ISOLATED_REASON, cursor],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,'upgrade')",
                [REPAIR_LATCH],
            )?;
            Ok(())
        })();
        if result.is_err() {
            conn.execute_batch("ROLLBACK TO recover_legacy_rcs; RELEASE recover_legacy_rcs")?;
        } else {
            conn.execute_batch("RELEASE recover_legacy_rcs")?;
        }
        return result;
    }
    if !has_snapshot_import_origin(conn, cursor)? {
        conn.execute(
            "UPDATE journal SET status='pending',reason=NULL,historical=1 WHERE cursor=? AND status='quarantined' AND reason='invalid_payload'",
            [cursor],
        )?;
    }
    Ok(())
}

pub(crate) fn observe_ordinary_snapshot_replay(
    conn: &Connection,
    generation: i64,
    cursor: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
        params![observed_key(cursor), generation],
    )?;
    Ok(())
}

pub(crate) fn consume_ordinary_snapshot_replay(
    conn: &Connection,
    generation: i64,
    cursor: i64,
) -> Result<(), Error> {
    if conn.execute(
        "DELETE FROM metadata WHERE k=? AND v=?",
        params![observed_key(cursor), generation],
    )? > 0
    {
        release_snapshot_origin_at_cursor(conn, cursor)?;
    }
    Ok(())
}

pub(crate) fn release_snapshot_origin_at_cursor(
    conn: &Connection,
    cursor: i64,
) -> Result<(), Error> {
    conn.execute("DELETE FROM metadata WHERE k=?", [origin_key(cursor)])?;
    conn.execute(
        "UPDATE journal SET reason=NULL WHERE cursor=? AND reason=?",
        params![cursor, RCS_ISOLATED_REASON],
    )?;
    Ok(())
}

pub(crate) fn release_snapshot_origins_for_envelope(
    conn: &Connection,
    envelope_id: &str,
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM metadata WHERE k IN (SELECT ?1 || cursor FROM journal WHERE envelope_id=?2)",
        params![SNAPSHOT_IMPORT_ORIGIN_PREFIX, envelope_id],
    )?;
    conn.execute(
        "UPDATE journal SET reason=NULL WHERE envelope_id=? AND reason=?",
        params![envelope_id, RCS_ISOLATED_REASON],
    )?;
    Ok(())
}

fn has_snapshot_import_origin(conn: &Connection, cursor: i64) -> Result<bool, Error> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM metadata WHERE k=?",
            [origin_key(cursor)],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn authenticated_rcs_event(ctx: &Ctx, wire: &[u8]) -> bool {
    let Some(envelope) = parse_wire(wire) else {
        return false;
    };
    if envelope.purpose != EnvelopePurpose::Event {
        return false;
    }
    match open_payload(ctx, &envelope) {
        Ok(Opened::Payload(
            PrivatePayload::RcsMessageReported { .. } | PrivatePayload::RcsMessageStatus { .. },
        )) => true,
        Ok(Opened::Payload(PrivatePayload::RcsConversationMetadata(metadata))) => {
            rcs_receive::valid_metadata(&metadata, envelope.producer_device_id)
        }
        _ => false,
    }
}

pub(crate) fn isolate_snapshot_rcs_event(
    conn: &Connection,
    ctx: &Ctx,
    cursor: i64,
    wire: &[u8],
) -> Result<(), Error> {
    let compactable_contact = compactable(wire) && is_authenticated_contact(ctx, wire);
    if (authenticated_rcs_event(ctx, wire) || compactable_contact)
        && has_snapshot_import_origin(conn, cursor)?
    {
        conn.execute(
            "UPDATE journal SET reason=? WHERE cursor=? AND status='pending'",
            params![RCS_ISOLATED_REASON, cursor],
        )?;
    }
    Ok(())
}

/// `drain_snapshot` hook once the generation's last record reached the journal.
pub(crate) fn drained(conn: &Connection, generation: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE projection_generations SET state='staging' WHERE generation=? AND state='draining'",
        params![generation],
    )?;
    Ok(())
}

fn restage_key(generation: i64) -> String {
    format!("projection_rcs_metadata_restage:{generation}")
}

fn fail(conn: &Connection, generation: i64, reason: &str) -> Result<(), Error> {
    conn.execute("DELETE FROM metadata WHERE k=?", [restage_key(generation)])?;
    conn.execute(
        "UPDATE projection_generations SET state='failed',reason=? WHERE generation=?",
        params![reason, generation],
    )?;
    Ok(())
}

/// Stages up to `limit` retained records of the newest unpromoted projection and promotes it
/// when none remain. Returns the apply ceiling (the snapshot high-water) while the projection
/// is unpromoted, `None` otherwise. Staged records count as `drained` so callers keep calling;
/// while the vault is locked nothing is staged and nothing is reported as remaining.
pub(crate) fn advance(
    conn: &Connection,
    ctx: &Ctx,
    limit: usize,
    report: &mut crate::ApplyReport,
) -> Result<Option<i64>, Error> {
    let row: Option<(i64, i64, String, i64, Option<i64>)> = conn
        .query_row(
            "SELECT generation,high_water,state,progress,remaining FROM projection_generations WHERE state IN ('draining','staging') ORDER BY generation DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((generation, high_water, state, mut progress, remaining)) = row else {
        return Ok(None);
    };
    if state == "draining" {
        return Ok(Some(high_water));
    }
    // Rows newer than the snapshot were applied before it was requested; replacing state
    // with the older snapshot would erase them.
    let stale = conn
        .query_row(
            "SELECT 1 FROM journal WHERE cursor>? AND status='applied' LIMIT 1",
            params![high_water],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if stale {
        fail(conn, generation, "stale_snapshot")?;
        return Ok(None);
    }
    let remaining = match remaining {
        Some(remaining) => remaining,
        None => conn.query_row(
            "SELECT COUNT(*) FROM projection_retained WHERE generation=? AND cursor>?",
            params![generation, progress],
            |r| r.get(0),
        )?,
    };
    let rows: Vec<(i64, Option<Vec<u8>>)> = {
        let mut query = conn.prepare(
            "SELECT COALESCE(LENGTH(j.wire),0),r.cursor,j.wire FROM projection_retained r LEFT JOIN journal j ON j.cursor=r.cursor WHERE r.generation=? AND r.cursor>? ORDER BY r.cursor LIMIT ?",
        )?;
        take_within_budget(
            query.query(params![generation, progress, to_i64(limit as u64)?])?,
            MAX_SNAPSHOT_PAGE_BYTES,
            |r| Ok((r.get(1)?, r.get(2)?)),
        )?
    };
    let mut staged = 0usize;
    for (cursor, wire) in rows {
        let Some(envelope) = wire.as_deref().and_then(parse_wire) else {
            fail(conn, generation, "missing_record")?;
            return Ok(None);
        };
        if envelope.validate().is_err() || envelope.vault_id != ctx.vault_id {
            fail(conn, generation, "malformed_envelope")?;
            return Ok(None);
        }
        if !ctx.keys.contains_key(&envelope.key_epoch) {
            if ctx.keys.is_empty() {
                // Locked: resume after unlock without claiming remaining work.
                break;
            }
            fail(conn, generation, "keys_unavailable")?;
            return Ok(None);
        }
        let payload = match open_payload(ctx, &envelope) {
            Ok(Opened::Payload(payload)) => Some(payload),
            Ok(Opened::UnknownEvent | Opened::PublisherPin(_)) => None,
            Err(reason) => {
                fail(conn, generation, reason.code())?;
                return Ok(None);
            }
        };
        if let Some(payload) = payload {
            learn_staged_compaction(conn, &envelope, &payload)?;
            let staged_ok = stage(
                conn,
                generation,
                &ctx.device_id.to_string(),
                &envelope.producer_device_id.to_string(),
                envelope.producer_sequence.0,
                payload,
            )?;
            if !staged_ok {
                fail(conn, generation, "invalid_payload")?;
                return Ok(None);
            }
        }
        progress = cursor;
        staged += 1;
    }
    let remaining = remaining
        .checked_sub(to_i64(staged as u64)?)
        .filter(|n| *n >= 0)
        .ok_or(Error::Database)?;
    conn.execute(
        "UPDATE projection_generations SET progress=?,remaining=? WHERE generation=?",
        params![progress, remaining, generation],
    )?;
    report.drained += staged;
    if remaining > 0 {
        if !ctx.keys.is_empty() {
            report.snapshot_remaining += u64::try_from(remaining).map_err(|_| Error::Database)?;
        }
        return Ok(Some(high_water));
    }
    let key = restage_key(generation);
    let mut restage_state = crate::get_meta(conn, &key)?
        .map(|v| {
            let (cursor, rem) = v.split_once(':').ok_or(Error::Database)?;
            Ok::<_, Error>((
                cursor.parse::<i64>().map_err(|_| Error::Database)?,
                rem.parse::<i64>().map_err(|_| Error::Database)?,
            ))
        })
        .transpose()?;
    if restage_state.is_none()
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_rcs_conversation_metadata WHERE generation=? AND exact_conversation_id=0)",
            [generation],
            |r| r.get::<_, bool>(0),
        )?
    {
        if ctx.keys.is_empty() {
            return Ok(Some(high_water));
        }
        conn.execute("DELETE FROM projection_rcs_conversation_metadata WHERE generation=?", [generation])?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM projection_retained WHERE generation=?",
            [generation],
            |r| r.get(0),
        )?;
        crate::set_meta(conn, &key, &format!("0:{total}"))?;
        if staged > 0 {
            report.snapshot_remaining += u64::try_from(total).map_err(|_| Error::Database)?;
            return Ok(Some(high_water));
        }
        restage_state = Some((0, total));
    }
    if let Some((after, rem)) = restage_state {
        if ctx.keys.is_empty() {
            return Ok(Some(high_water));
        }
        if limit == 0 && rem > 0 {
            report.snapshot_remaining += u64::try_from(rem).map_err(|_| Error::Database)?;
            return Ok(Some(high_water));
        }
        let rows: Vec<(i64, Option<Vec<u8>>)> = {
            let mut query = conn.prepare(
                "SELECT COALESCE(LENGTH(j.wire),0),r.cursor,j.wire FROM projection_retained r LEFT JOIN journal j ON j.cursor=r.cursor WHERE r.generation=? AND r.cursor>? ORDER BY r.cursor LIMIT ?",
            )?;
            take_within_budget(
                query.query(params![generation, after, to_i64(limit as u64)?])?,
                MAX_SNAPSHOT_PAGE_BYTES,
                |r| Ok((r.get(1)?, r.get(2)?)),
            )?
        };
        if rows.is_empty() && rem > 0 {
            return Err(Error::Database);
        }
        let mut last_cursor = after;
        let mut restaged = 0;
        for (cursor, wire) in rows {
            let Some(envelope) = wire.as_deref().and_then(parse_wire) else {
                fail(conn, generation, "missing_record")?;
                return Ok(None);
            };
            if envelope.validate().is_err() || envelope.vault_id != ctx.vault_id {
                fail(conn, generation, "malformed_envelope")?;
                return Ok(None);
            }
            if !ctx.keys.contains_key(&envelope.key_epoch) {
                fail(conn, generation, "keys_unavailable")?;
                return Ok(None);
            }
            let opened = match open_payload(ctx, &envelope) {
                Ok(opened) => opened,
                Err(reason) => {
                    fail(conn, generation, reason.code())?;
                    return Ok(None);
                }
            };
            if let Opened::Payload(payload @ PrivatePayload::RcsConversationMetadata(_)) = opened {
                learn_staged_compaction(conn, &envelope, &payload)?;
                let PrivatePayload::RcsConversationMetadata(metadata) = payload else {
                    unreachable!()
                };
                let producer = envelope.producer_device_id.to_string();
                if !stage_rcs_conversation_metadata(
                    &Staging {
                        conn,
                        generation,
                        producer: &producer,
                        sequence: to_i64(envelope.producer_sequence.0)?,
                    },
                    metadata,
                )? {
                    fail(conn, generation, "invalid_payload")?;
                    return Ok(None);
                }
            }
            last_cursor = cursor;
            restaged += 1;
        }
        report.drained += restaged;
        let more = rem
            .checked_sub(to_i64(restaged as u64)?)
            .filter(|n| *n >= 0)
            .ok_or(Error::Database)?;
        if more > 0 {
            crate::set_meta(conn, &key, &format!("{last_cursor}:{more}"))?;
            report.snapshot_remaining += u64::try_from(more).map_err(|_| Error::Database)?;
            return Ok(Some(high_water));
        }
        conn.execute("DELETE FROM metadata WHERE k=?", [&key])?;
    }
    promote(
        conn,
        ctx,
        generation,
        high_water,
        &ctx.device_id.to_string(),
    )?;
    Ok(None)
}

/// Learns staged contact and RCS metadata records into the compaction frontier, as live apply does. Promotion
/// decides owed members from the frontier, and a staged publication or member is otherwise not
/// known there. Learning is idempotent, and it keeps no effect of the record itself.
fn learn_staged_compaction(
    conn: &Connection,
    envelope: &crate::Envelope,
    payload: &PrivatePayload,
) -> Result<(), Error> {
    if !matches!(
        payload,
        PrivatePayload::ContactUpserted { .. }
            | PrivatePayload::ContactRemoved { .. }
            | PrivatePayload::ContactBookDeletedMember { .. }
            | PrivatePayload::RcsConversationMetadata(_)
    ) {
        return Ok(());
    }
    crate::learn_compaction(
        conn,
        crate::compaction_identity(payload).as_deref(),
        &envelope.producer_device_id.to_string(),
        to_i64(envelope.producer_sequence.0)?,
        envelope.compaction.as_ref(),
    )
}

/// RCS events and compactable contacts retained by an in-flight authoritative snapshot must not
/// update live state before promotion. Contacts otherwise retain their normal suppression path;
/// malformed records remain available for the regular quarantine path.
pub(crate) enum RcsLiveApply {
    Defer,
    ApplyOrdinary,
}

pub(crate) fn rcs_live_apply(
    conn: &Connection,
    ctx: &Ctx,
    cursor: i64,
    wire: &[u8],
) -> Result<Option<RcsLiveApply>, Error> {
    let rcs_event = authenticated_rcs_event(ctx, wire);
    let compactable_contact = compactable(wire) && is_authenticated_contact(ctx, wire);
    if !rcs_event && !compactable_contact {
        return Ok(None);
    }
    if has_snapshot_import_origin(conn, cursor)? {
        isolate_snapshot_rcs_event(conn, ctx, cursor, wire)?;
        Ok(Some(RcsLiveApply::Defer))
    } else if rcs_event {
        Ok(Some(RcsLiveApply::ApplyOrdinary))
    } else {
        Ok(None)
    }
}

/// Reduces one authenticated retained payload. `Ok(false)` means it failed validation.
fn stage(
    conn: &Connection,
    generation: i64,
    me: &str,
    producer: &str,
    sequence: u64,
    payload: PrivatePayload,
) -> Result<bool, Error> {
    // Shape errors from the shared contact/media validators are validation failures, like
    // live apply's quarantine; anything else is a real database error.
    match reduce(conn, generation, me, producer, sequence, payload) {
        Err(Error::InvalidRequest(_)) => Ok(false),
        other => other,
    }
}

pub(super) fn reduce(
    conn: &Connection,
    generation: i64,
    me: &str,
    producer: &str,
    sequence: u64,
    payload: PrivatePayload,
) -> Result<bool, Error> {
    let Ok(sequence) = i64::try_from(sequence) else {
        return Ok(false);
    };
    let staging = Staging {
        conn,
        generation,
        producer,
        sequence,
    };
    match payload {
        PrivatePayload::RcsMessageReported {
            message_id,
            rcs_reported,
        } => {
            conn.execute(
                "INSERT INTO projection_rcs_message_status(generation,message_id,status_rank,rcs_reported) VALUES(?,?,?,?) ON CONFLICT(generation,message_id) DO UPDATE SET rcs_reported=MAX(rcs_reported,excluded.rcs_reported)",
                params![generation, message_id.to_string(), 0, rcs_reported],
            )?;
            Ok(true)
        }
        PrivatePayload::RcsMessageStatus {
            message_id,
            status,
            rcs_reported,
        } => {
            conn.execute(
                "INSERT INTO projection_rcs_message_status(generation,message_id,status_rank,rcs_reported) VALUES(?,?,?,?) ON CONFLICT(generation,message_id) DO UPDATE SET status_rank=MAX(projection_rcs_message_status.status_rank,excluded.status_rank),rcs_reported=MAX(projection_rcs_message_status.rcs_reported,excluded.rcs_reported)",
                params![generation, message_id.to_string(), crate::rcs_receive::status_rank(status), rcs_reported],
            )?;
            Ok(true)
        }
        PrivatePayload::RcsConversationMetadata(metadata) => {
            stage_rcs_conversation_metadata(&staging, metadata)
        }
        deletion @ (PrivatePayload::ContactBookDeleted { .. }
        | PrivatePayload::ContactBookDeletedMember { .. }) => {
            stage_deletion(conn, generation, me, &deletion)
        }
        // Own contact books are local truth, rebuilt by rescanning the OS provider.
        PrivatePayload::ContactBookState { .. }
        | PrivatePayload::ContactUpserted { .. }
        | PrivatePayload::ContactRemoved { .. }
            if producer == me =>
        {
            Ok(true)
        }
        payload @ (PrivatePayload::ContactBookState { .. }
        | PrivatePayload::ContactUpserted { .. }
        | PrivatePayload::ContactRemoved { .. }) => {
            // Same receive-side photo rewriting as live apply (descriptor -> local reference).
            let Some(payload) = contact_media::ingest(conn, payload)? else {
                return Ok(false);
            };
            stage_contact_payload(conn, generation, producer, &payload)
        }
        PrivatePayload::NotificationPosted { notification } => {
            stage_notification_posted(&staging, me, notification)
        }
        PrivatePayload::NotificationRemoved { target, instance } => {
            stage_notification_removed(&staging, me, target, instance)
        }
        PrivatePayload::AppFilter {
            filter,
            logical_revision,
            writer_device_id,
        } => stage_app_filter(&staging, filter, logical_revision, writer_device_id),
        PrivatePayload::ConversationPin {
            conversation_id,
            pinned,
            logical_revision,
            writer_device_id,
        } => stage_conversation_pin(
            &staging,
            conversation_id,
            pinned,
            logical_revision,
            writer_device_id,
        ),
        PrivatePayload::ConversationNickname {
            conversation_id,
            nickname,
            logical_revision,
            writer_device_id,
        } => stage_conversation_nickname(
            &staging,
            conversation_id,
            nickname,
            logical_revision,
            writer_device_id,
        ),
        PrivatePayload::ConversationFolder {
            conversation_id,
            folder,
            archived_through_ms,
            logical_revision,
            writer_device_id,
        } => stage_conversation_folder(
            &staging,
            conversation_id,
            folder,
            archived_through_ms,
            logical_revision,
            writer_device_id,
        ),
        PrivatePayload::SenderBlocklist {
            numbers,
            can_unblock,
            logical_revision,
            writer_device_id,
        } => stage_sender_blocklist(
            &staging,
            numbers,
            can_unblock,
            logical_revision,
            writer_device_id,
        ),
        PrivatePayload::SenderUnblockRequest {
            request_id,
            conversation_id,
            numbers,
            target_device_id,
            writer_device_id,
            created_at_ms,
        } => stage_sender_unblock_request(
            &staging,
            request_id,
            conversation_id,
            numbers,
            target_device_id,
            writer_device_id,
            created_at_ms,
        ),
        PrivatePayload::SenderUnblockResult {
            request_id,
            outcome,
            writer_device_id,
        } => stage_sender_unblock_result(&staging, request_id, outcome, writer_device_id),
        PrivatePayload::ConversationTone {
            seed,
            palette_index,
            logical_revision,
            writer_device_id,
        } => stage_conversation_tone(
            &staging,
            seed,
            palette_index,
            logical_revision,
            writer_device_id,
        ),
        PrivatePayload::NotificationPreferences {
            preferences,
            logical_revision,
            writer_device_id,
        } => stage_notification_preferences(
            &staging,
            preferences,
            logical_revision,
            writer_device_id,
        ),
        // Edit requests/results, dismissals and unknown kinds carry no staged state.
        _ => Ok(true),
    }
}

/// The stage one private record is reduced into: its generation, producer and sequence.
#[derive(Clone, Copy)]
struct Staging<'a> {
    conn: &'a Connection,
    generation: i64,
    producer: &'a str,
    sequence: i64,
}

fn stage_rcs_conversation_metadata(
    staging: &Staging<'_>,
    metadata: crate::rcs_receive::RcsConversationMetadata,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    let producer_id = producer
        .parse()
        .map_err(|_| Error::InvalidRequest("producer"))?;
    if !crate::rcs_receive::valid_metadata(&metadata, producer_id) {
        return Ok(false);
    }
    let conversation_id = metadata.conversation_id;
    conn.execute(
        "INSERT INTO projection_rcs_conversation_metadata(generation,conversation_id,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence,exact_conversation_id) VALUES(?,?,?,?,?,?,?,?,1) ON CONFLICT(generation,conversation_id) DO UPDATE SET rcs_encryption=excluded.rcs_encryption,rcs_history_gap=excluded.rcs_history_gap,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,producer_device_id=excluded.producer_device_id,source_sequence=excluded.source_sequence WHERE excluded.logical_revision>projection_rcs_conversation_metadata.logical_revision OR (excluded.logical_revision=projection_rcs_conversation_metadata.logical_revision AND excluded.writer_device_id>projection_rcs_conversation_metadata.writer_device_id)",
        params![generation, conversation_id.to_string(), metadata.rcs_encryption.map(i64::from), metadata.rcs_history_gap, to_i64(metadata.logical_revision)?, metadata.writer_device_id, producer, sequence],
    )?;
    Ok(true)
}

fn stage_notification_posted(
    staging: &Staging<'_>,
    me: &str,
    notification: NotificationWire,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !notifications::valid_wire(&notification) || notification.target.source_device_id != producer
    {
        return Ok(false);
    }
    if producer != me {
        stage_post(conn, generation, &notification, sequence)?;
    }
    Ok(true)
}

fn stage_notification_removed(
    staging: &Staging<'_>,
    me: &str,
    target: NotificationTarget,
    instance: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !notifications::valid_target(&target)
        || !notifications::valid(&instance)
        || target.source_device_id != producer
    {
        return Ok(false);
    }
    if producer != me {
        stage_removal(conn, generation, &target, sequence)?;
    }
    Ok(true)
}

fn stage_app_filter(
    staging: &Staging<'_>,
    filter: AppFilter,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !notifications::valid_filter_event(&filter, logical_revision, &writer_device_id, producer) {
        return Ok(false);
    }
    conn.execute(
        "INSERT INTO projection_filters(generation,source_device_id,package_name,app_name,muted,source_sequence,producer_device_id,logical_revision,writer_device_id) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(generation,source_device_id,package_name) DO UPDATE SET app_name=excluded.app_name,muted=excluded.muted,source_sequence=excluded.source_sequence,producer_device_id=excluded.producer_device_id,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id WHERE excluded.logical_revision>projection_filters.logical_revision OR (excluded.logical_revision=projection_filters.logical_revision AND excluded.writer_device_id>projection_filters.writer_device_id)",
        params![generation, filter.source_device_id, filter.package_name, filter.app_name, filter.muted, sequence, producer, to_i64(logical_revision)?, writer_device_id],
    )?;
    Ok(true)
}

fn stage_conversation_pin(
    staging: &Staging<'_>,
    conversation_id: crate::ConversationId,
    pinned: bool,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !conversation_pinning::valid_event(
        conversation_id,
        logical_revision,
        &writer_device_id,
        producer,
    ) {
        return Ok(false);
    }
    conn.execute("INSERT INTO projection_conversation_pins(generation,conversation_id,pinned,source_sequence,producer_device_id,logical_revision,writer_device_id) VALUES(?,?,?,?,?,?,?) ON CONFLICT(generation,conversation_id) DO UPDATE SET pinned=excluded.pinned,source_sequence=excluded.source_sequence,producer_device_id=excluded.producer_device_id,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id WHERE excluded.logical_revision>projection_conversation_pins.logical_revision OR (excluded.logical_revision=projection_conversation_pins.logical_revision AND (excluded.writer_device_id>projection_conversation_pins.writer_device_id OR (excluded.writer_device_id=projection_conversation_pins.writer_device_id AND excluded.source_sequence>projection_conversation_pins.source_sequence)))", params![generation, conversation_id.to_string(), pinned, sequence, producer, to_i64(logical_revision)?, writer_device_id])?;
    Ok(true)
}

fn stage_conversation_nickname(
    staging: &Staging<'_>,
    conversation_id: crate::ConversationId,
    nickname: Option<String>,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !conversation_nicknames::valid_event(
        conversation_id,
        nickname.as_deref(),
        logical_revision,
        &writer_device_id,
        producer,
    ) {
        return Ok(false);
    }
    conn.execute("INSERT INTO projection_conversation_nicknames(generation,conversation_id,nickname,source_sequence,producer_device_id,logical_revision,writer_device_id) VALUES(?,?,?,?,?,?,?) ON CONFLICT(generation,conversation_id) DO UPDATE SET nickname=excluded.nickname,source_sequence=excluded.source_sequence,producer_device_id=excluded.producer_device_id,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id WHERE excluded.logical_revision>projection_conversation_nicknames.logical_revision OR (excluded.logical_revision=projection_conversation_nicknames.logical_revision AND (excluded.writer_device_id>projection_conversation_nicknames.writer_device_id OR (excluded.writer_device_id=projection_conversation_nicknames.writer_device_id AND excluded.source_sequence>projection_conversation_nicknames.source_sequence)))", params![generation, conversation_id.to_string(), nickname, sequence, producer, to_i64(logical_revision)?, writer_device_id])?;
    Ok(true)
}

fn stage_conversation_folder(
    staging: &Staging<'_>,
    conversation_id: crate::ConversationId,
    folder: crate::ConversationFolder,
    archived_through_ms: Option<i64>,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !conversation_folders::valid_event(
        conversation_id,
        folder,
        archived_through_ms,
        logical_revision,
        &writer_device_id,
        producer,
    ) {
        return Ok(false);
    }
    conn.execute("INSERT INTO projection_conversation_folders(generation,conversation_id,folder,archived_through_ms,source_sequence,producer_device_id,logical_revision,writer_device_id) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(generation,conversation_id) DO UPDATE SET folder=excluded.folder,archived_through_ms=excluded.archived_through_ms,source_sequence=excluded.source_sequence,producer_device_id=excluded.producer_device_id,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id WHERE excluded.logical_revision>projection_conversation_folders.logical_revision OR (excluded.logical_revision=projection_conversation_folders.logical_revision AND (excluded.writer_device_id>projection_conversation_folders.writer_device_id OR (excluded.writer_device_id=projection_conversation_folders.writer_device_id AND excluded.source_sequence>projection_conversation_folders.source_sequence)))", params![generation, conversation_id.to_string(), folder.as_str(), archived_through_ms, sequence, producer, to_i64(logical_revision)?, writer_device_id])?;
    Ok(true)
}

fn stage_sender_blocklist(
    staging: &Staging<'_>,
    numbers: Vec<String>,
    can_unblock: bool,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !crate::sender_blocklist::valid_blocklist(
        &numbers,
        logical_revision,
        &writer_device_id,
        producer,
    ) {
        return Ok(false);
    }
    conn.execute("INSERT INTO projection_sender_blocklists(generation,producer_device_id,numbers,can_unblock,logical_revision,writer_device_id,source_sequence) VALUES(?,?,?,?,?,?,?) ON CONFLICT(generation,producer_device_id) DO UPDATE SET numbers=excluded.numbers,can_unblock=excluded.can_unblock,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,source_sequence=excluded.source_sequence WHERE excluded.logical_revision>projection_sender_blocklists.logical_revision OR (excluded.logical_revision=projection_sender_blocklists.logical_revision AND excluded.writer_device_id>projection_sender_blocklists.writer_device_id)", params![generation,producer,crate::json(&numbers)?,can_unblock,to_i64(logical_revision)?,writer_device_id,sequence])?;
    Ok(true)
}

fn stage_sender_unblock_request(
    staging: &Staging<'_>,
    request_id: uuid::Uuid,
    conversation_id: crate::ConversationId,
    numbers: Vec<String>,
    target_device_id: String,
    writer_device_id: String,
    created_at_ms: i64,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        ..
    } = *staging;
    if !crate::sender_blocklist::valid_request(
        conversation_id,
        &numbers,
        &target_device_id,
        &writer_device_id,
        producer,
        created_at_ms,
    ) {
        return Ok(false);
    }
    let conversation_id = crate::conversation_merge::survivor(conn, conversation_id)?;
    conn.execute("INSERT INTO projection_sender_unblock_requests(generation,request_id,conversation_id,target_device_id,numbers,status,created_at_ms) VALUES(?,?,?,?,?,'pending',?) ON CONFLICT(generation,request_id) DO NOTHING", params![generation,request_id.to_string(),conversation_id.to_string(),target_device_id,crate::json(&numbers)?,created_at_ms])?;
    Ok(true)
}

fn stage_sender_unblock_result(
    staging: &Staging<'_>,
    request_id: uuid::Uuid,
    outcome: crate::SenderUnblockOutcome,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        ..
    } = *staging;
    if writer_device_id != producer {
        return Ok(false);
    }
    conn.execute("UPDATE projection_sender_unblock_requests SET status=? WHERE generation=? AND request_id=? AND target_device_id=? AND status='pending'", params![crate::sender_blocklist::outcome_code(outcome), generation, request_id.to_string(), producer])?;
    Ok(true)
}

fn stage_conversation_tone(
    staging: &Staging<'_>,
    seed: String,
    palette_index: Option<u8>,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !conversation_tones::valid_event(
        &seed,
        palette_index,
        logical_revision,
        &writer_device_id,
        producer,
    ) {
        return Ok(false);
    }
    conn.execute("INSERT INTO projection_conversation_tones(generation,seed,palette_index,source_sequence,producer_device_id,logical_revision,writer_device_id) VALUES(?,?,?,?,?,?,?) ON CONFLICT(generation,seed) DO UPDATE SET palette_index=excluded.palette_index,source_sequence=excluded.source_sequence,producer_device_id=excluded.producer_device_id,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id WHERE excluded.logical_revision>projection_conversation_tones.logical_revision OR (excluded.logical_revision=projection_conversation_tones.logical_revision AND excluded.writer_device_id>projection_conversation_tones.writer_device_id)", params![generation, seed, palette_index, sequence, producer, to_i64(logical_revision)?, writer_device_id])?;
    Ok(true)
}

fn stage_notification_preferences(
    staging: &Staging<'_>,
    preferences: crate::NotificationPreferences,
    logical_revision: u64,
    writer_device_id: String,
) -> Result<bool, Error> {
    let Staging {
        conn,
        generation,
        producer,
        sequence,
    } = *staging;
    if !notification_preferences::valid_event(logical_revision, &writer_device_id, producer) {
        return Ok(false);
    }
    conn.execute("INSERT INTO projection_notification_preferences(generation,message_banners,mirrored_banners,preview,mute_with_heads,show_source,source_sequence,producer_device_id,logical_revision,writer_device_id) VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(generation) DO UPDATE SET message_banners=excluded.message_banners,mirrored_banners=excluded.mirrored_banners,preview=excluded.preview,mute_with_heads=excluded.mute_with_heads,show_source=excluded.show_source,source_sequence=excluded.source_sequence,producer_device_id=excluded.producer_device_id,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id WHERE excluded.logical_revision>projection_notification_preferences.logical_revision OR (excluded.logical_revision=projection_notification_preferences.logical_revision AND excluded.writer_device_id>projection_notification_preferences.writer_device_id)", params![generation, preferences.message_banners, preferences.mirrored_banners, notification_preferences::preview_code(preferences.preview), preferences.mute_with_heads, preferences.show_source, sequence, producer, to_i64(logical_revision)?, writer_device_id])?;
    Ok(true)
}

/// The publication-generation merge of a staged contact upsert. Staged rows always carry a
/// generation (a stage with unknown provenance is failed), so the fallback is the staged book's.
fn staged_publication_merge() -> String {
    contacts::publication_generation_merge(
        "projection_contacts",
        "(SELECT book_generation FROM projection_books WHERE generation=excluded.generation AND book_id=excluded.book_id)",
    )
}

/// Owner of `book_id` as staged in this generation, else as currently materialized.
fn known_owner(conn: &Connection, generation: i64, book_id: &str) -> Result<Option<String>, Error> {
    let staged: Option<String> = conn
        .query_row(
            "SELECT owner_device_id FROM projection_books WHERE generation=? AND book_id=?",
            params![generation, book_id],
            |r| r.get(0),
        )
        .optional()?;
    if staged.is_some() {
        return Ok(staged);
    }
    Ok(conn
        .query_row(
            "SELECT owner_device_id FROM contact_books WHERE id=?",
            [book_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Mirrors `contacts::apply_book`/`apply_peer` against the stage. `Ok(true)` also covers
/// authorized-but-ignored records (foreign owner), which live apply quarantines without effect.
fn stage_contact_payload(
    conn: &Connection,
    generation: i64,
    producer: &str,
    payload: &PrivatePayload,
) -> Result<bool, Error> {
    match payload {
        PrivatePayload::ContactBookState { book } => {
            stage_book(conn, generation, producer, book)?;
            Ok(true)
        }
        PrivatePayload::ContactUpserted { book, contact } => {
            if !stage_book(conn, generation, producer, book)? {
                if let Ok((id, _, _)) = contacts::peer_contact(contact, contacts::req(book, "id")?)
                {
                    keep_covered_book_contact(conn, generation, producer, book, &id)?;
                }
                return Ok(true);
            }
            let book_id = contacts::req(book, "id")?;
            let (id, revision, body) = contacts::peer_contact(contact, book_id)?;
            let owner = contacts::publication_owner(conn, book)?;
            let book_generation = contacts::revision(book, "generation")?;
            let covered: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projection_deleted_members WHERE generation=? AND book_id=? AND contact_id=? AND owner_device_id=? AND book_generation>=?)",
                params![generation, book_id, id, owner, book_generation],
                |row| row.get(0),
            )?;
            if covered
                || contact_book_deletion::member_covers(
                    conn,
                    book_id,
                    &id,
                    &owner,
                    book_generation,
                )?
            {
                return Ok(true);
            }
            if known_book(conn, generation, book_id)?.is_none()
                && contact_book_deletion::blocks_recreation(
                    conn,
                    producer,
                    book_id,
                    book_generation,
                )?
            {
                return Ok(true);
            }
            conn.execute(
                &format!(
                    "INSERT INTO projection_contacts(generation,book_id,contact_id,revision,body,deleted_at,publication_owner,publication_generation) VALUES(?,?,?,?,?,NULL,?,?) ON CONFLICT(generation,book_id,contact_id) DO UPDATE SET revision=CASE WHEN excluded.revision>projection_contacts.revision THEN excluded.revision ELSE projection_contacts.revision END,body=CASE WHEN excluded.revision>projection_contacts.revision THEN excluded.body ELSE projection_contacts.body END,deleted_at=CASE WHEN excluded.revision>projection_contacts.revision THEN NULL ELSE projection_contacts.deleted_at END,publication_owner=excluded.publication_owner,publication_generation={} WHERE excluded.revision>=projection_contacts.revision",
                    staged_publication_merge()
                ),
                params![generation, book_id, id, revision, crate::json(&body)?, owner, book_generation],
            )?;
            Ok(true)
        }
        PrivatePayload::ContactRemoved {
            book_id,
            contact_id,
            tombstone,
        } => {
            if contacts::req(tombstone, "contact_id")? != contact_id {
                return Ok(false);
            }
            // Self-contained tombstones stage their book first (compacted [removal, book]).
            if let Some(book) = tombstone.get("book") {
                if contacts::req(book, "id")? != book_id {
                    return Ok(false);
                }
                if !stage_book(conn, generation, producer, book)? {
                    keep_covered_book_contact(conn, generation, producer, book, contact_id)?;
                    return Ok(true);
                }
            }
            // Without an embedded book the removal is judged by the book's generation as known.
            if tombstone.get("book").is_none() {
                let owner =
                    known_owner(conn, generation, book_id)?.unwrap_or_else(|| producer.to_owned());
                if staged_covered(conn, generation, book_id, &owner, None)? {
                    let book_generation =
                        known_book(conn, generation, book_id)?.map_or(0, |(_, stored)| stored);
                    keep_covered_contact(
                        conn,
                        generation,
                        book_id,
                        contact_id,
                        &owner,
                        book_generation,
                    )?;
                    return Ok(true);
                }
            }
            let revision = contacts::revision(tombstone, "revision")?;
            let Some(deleted_at) = tombstone.get("deleted_at").and_then(Value::as_i64) else {
                return Ok(false);
            };
            let Some(restored) = tombstone.get("restored_contact") else {
                return Ok(false);
            };
            let (id, body_revision, body) = contacts::peer_contact(restored, book_id)?;
            if id != *contact_id || body_revision != revision {
                return Ok(false);
            }
            if !known_owner(conn, generation, book_id)?
                .map(|owner| contacts::owner_or_successor(conn, &owner, producer))
                .transpose()?
                .unwrap_or(false)
            {
                return Ok(true);
            }
            let provenance = if let Some(book) = tombstone.get("book") {
                Some((
                    contacts::req(book, "owner_device_id")?.to_owned(),
                    contacts::revision(book, "generation")?,
                ))
            } else {
                known_book(conn, generation, book_id)?
            };
            let (owner, book_generation) = provenance.unwrap_or_else(|| (producer.to_owned(), 0));
            let owner = contacts::terminal_owner(conn, &owner)?;
            // Covered like a staged upsert, so a removal under a retained member recreates nothing.
            let member_covered: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projection_deleted_members WHERE generation=? AND book_id=? AND contact_id=? AND owner_device_id=? AND book_generation>=?)",
                params![generation, book_id, id, owner, book_generation],
                |row| row.get(0),
            )?;
            if member_covered
                || contact_book_deletion::member_covers(
                    conn,
                    book_id,
                    &id,
                    &owner,
                    book_generation,
                )?
            {
                return Ok(true);
            }
            conn.execute(
                &format!(
                    "INSERT INTO projection_contacts(generation,book_id,contact_id,revision,body,deleted_at,publication_owner,publication_generation) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(generation,book_id,contact_id) DO UPDATE SET revision=CASE WHEN excluded.revision>projection_contacts.revision THEN excluded.revision ELSE projection_contacts.revision END,body=CASE WHEN excluded.revision>projection_contacts.revision THEN excluded.body ELSE projection_contacts.body END,deleted_at=CASE WHEN excluded.revision>projection_contacts.revision THEN excluded.deleted_at ELSE projection_contacts.deleted_at END,publication_owner=excluded.publication_owner,publication_generation={} WHERE excluded.revision>=projection_contacts.revision",
                    staged_publication_merge()
                ),
                params![generation, book_id, id, revision, crate::json(&body)?, deleted_at, owner, book_generation],
            )?;
            Ok(true)
        }
        _ => Ok(true),
    }
}

/// Keeps an authorized book record's contact that staging drops because a staged fence covers it.
/// Promotion owes that contact a member if no terminal member covers it. Unauthorized records keep
/// nothing, as staging ignores them.
fn keep_covered_book_contact(
    conn: &Connection,
    generation: i64,
    producer: &str,
    book: &Value,
    contact_id: &str,
) -> Result<(), Error> {
    if !contacts::owner_or_successor(conn, contacts::req(book, "owner_device_id")?, producer)? {
        return Ok(());
    }
    let owner = contacts::publication_owner(conn, book)?;
    let book_generation = contacts::revision(book, "generation")?;
    keep_covered_contact(
        conn,
        generation,
        contacts::req(book, "id")?,
        contact_id,
        &owner,
        book_generation,
    )
}

/// Records a covered contact for promotion, when a staged fence of `owner` covers the given
/// generation (`staged_covered`). Duplicates of one contact keep the first record.
fn keep_covered_contact(
    conn: &Connection,
    generation: i64,
    book_id: &str,
    contact_id: &str,
    owner: &str,
    book_generation: i64,
) -> Result<(), Error> {
    if !staged_covered(conn, generation, book_id, owner, Some(book_generation))? {
        return Ok(());
    }
    conn.execute(
        "INSERT OR IGNORE INTO projection_covered_contacts(generation,book_id,contact_id,owner_device_id,book_generation) VALUES(?,?,?,?,?)",
        params![generation, book_id, contact_id, owner, book_generation],
    )?;
    Ok(())
}

/// Stages a vault-wide deletion fence or member record. Nothing live changes here: the fence
/// takes effect at promotion. Records of a book this device owns, or of a succeeded owner, are
/// ignored as live apply ignores them.
fn stage_deletion(
    conn: &Connection,
    generation: i64,
    me: &str,
    payload: &PrivatePayload,
) -> Result<bool, Error> {
    match payload {
        PrivatePayload::ContactBookDeleted {
            book_id,
            owner_device_id,
            generation: deleted_generation,
            deleted_at_ms,
        } => {
            contact_book_deletion::check_ids(book_id, owner_device_id)?;
            if contact_book_deletion::owner_ignored(conn, me, owner_device_id)? {
                return Ok(true);
            }
            let deleted_generation = contacts::canonical_decimal(deleted_generation)?;
            conn.execute(
                "INSERT INTO projection_deleted_books(generation,book_id,owner_device_id,book_generation,deleted_at_ms) VALUES(?,?,?,?,?) ON CONFLICT(generation,book_id,owner_device_id) DO UPDATE SET book_generation=excluded.book_generation,deleted_at_ms=excluded.deleted_at_ms WHERE excluded.book_generation>projection_deleted_books.book_generation",
                params![generation, book_id, owner_device_id, deleted_generation, deleted_at_ms],
            )?;
            Ok(true)
        }
        PrivatePayload::ContactBookDeletedMember {
            book_id,
            contact_id,
            owner_device_id,
            generation: member_generation,
        } => {
            contact_book_deletion::check_ids(book_id, owner_device_id)?;
            if contact_book_deletion::owner_ignored(conn, me, owner_device_id)? {
                return Ok(true);
            }
            let member_generation = contacts::canonical_decimal(member_generation)?;
            conn.execute(
                "INSERT INTO projection_deleted_members(generation,book_id,contact_id,owner_device_id,book_generation) VALUES(?,?,?,?,?) ON CONFLICT(generation,book_id,contact_id,owner_device_id) DO UPDATE SET book_generation=MAX(book_generation,excluded.book_generation)",
                params![generation, book_id, contact_id, owner_device_id, member_generation],
            )?;
            conn.execute(
                "DELETE FROM projection_contacts WHERE generation=? AND book_id=? AND contact_id=? AND publication_owner=? AND publication_generation<=?",
                params![generation, book_id, contact_id, owner_device_id, member_generation],
            )?;
            Ok(true)
        }
        _ => Ok(true),
    }
}

/// Whether a record of `book_id` owned by `owner` at `record_generation` is fenced: a deletion of
/// that owner staged in this generation or already live covers every record at or below its fence
/// generation. `None` judges the book's generation as known to this stage: a book of another owner
/// is never covered, and an absent book is covered by any fence.
fn staged_covered(
    conn: &Connection,
    generation: i64,
    book_id: &str,
    owner: &str,
    record_generation: Option<i64>,
) -> Result<bool, Error> {
    let fenced: Option<i64> = conn.query_row(
        "SELECT MAX(g) FROM (SELECT book_generation AS g FROM projection_deleted_books WHERE generation=?1 AND book_id=?2 AND owner_device_id=?3 UNION ALL SELECT generation AS g FROM deleted_contact_books WHERE book_id=?2 AND owner_device_id=?3)",
        params![generation, book_id, owner],
        |row| row.get(0),
    )?;
    let Some(fenced) = fenced else {
        return Ok(false);
    };
    let record = match record_generation {
        Some(record) => record,
        None => match known_book(conn, generation, book_id)? {
            Some((stored_owner, stored)) if stored_owner == owner => stored,
            Some(_) => return Ok(false),
            None => 0,
        },
    };
    Ok(record <= fenced)
}

/// Owner and generation of the book as this stage knows it: the staged book, else the live one.
fn known_book(
    conn: &Connection,
    generation: i64,
    book_id: &str,
) -> Result<Option<(String, i64)>, Error> {
    let staged = conn
        .query_row(
            "SELECT owner_device_id,book_generation FROM projection_books WHERE generation=? AND book_id=?",
            params![generation, book_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if staged.is_some() {
        return Ok(staged);
    }
    Ok(conn
        .query_row(
            "SELECT owner_device_id,generation FROM contact_books WHERE id=?",
            [book_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Stages book state. `Ok(false)` means the producer does not own the book or a deletion
/// fence covers the publication (ignored record).
fn stage_book(
    conn: &Connection,
    generation: i64,
    producer: &str,
    book: &Value,
) -> Result<bool, Error> {
    let id = contacts::req(book, "id")?;
    if !contacts::owner_or_successor(conn, contacts::req(book, "owner_device_id")?, producer)? {
        return Ok(false);
    }
    let book_generation = contacts::revision(book, "generation")?;
    let owner = contacts::publication_owner(conn, book)?;
    if staged_covered(conn, generation, id, &owner, Some(book_generation))? {
        return Ok(false);
    }
    if !known_owner(conn, generation, id)?
        .map(|known| contacts::owner_or_successor(conn, &known, producer))
        .transpose()?
        .unwrap_or(true)
    {
        return Ok(false);
    }
    let staged: Option<(i64, String)> = conn
        .query_row(
            "SELECT book_generation,body FROM projection_books WHERE generation=? AND book_id=?",
            params![generation, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // Same rules as live apply: record order is not authoritative within a generation, and a
    // replaced book is terminal at any generation.
    if let Some((staged_generation, staged_body)) = staged {
        let staged_body: Value = serde_json::from_str(&staged_body).map_err(|_| Error::Database)?;
        if contacts::replaced(&staged_body)
            || !contacts::book_supersedes(staged_generation, &staged_body, book_generation, book)?
        {
            return Ok(true);
        }
    } else {
        contacts::book_state_revision(book)?;
    }
    if known_book(conn, generation, id)?.is_none()
        && contact_book_deletion::blocks_recreation(conn, producer, id, book_generation)?
    {
        return Ok(true);
    }
    let mut body = book.clone();
    contacts::strip_sources(&mut body);
    conn.execute(
        "INSERT INTO projection_books(generation,book_id,owner_device_id,book_generation,state,body) VALUES(?,?,?,?,?,?) ON CONFLICT(generation,book_id) DO UPDATE SET book_generation=excluded.book_generation,state=excluded.state,body=excluded.body",
        params![
            generation,
            id,
            owner,
            book_generation,
            book.get("state").and_then(Value::as_str).unwrap_or("active"),
            crate::json(&body)?
        ],
    )?;
    Ok(true)
}

/// Mirrors `notifications::upsert_notification` (lifetime tombstones are permanent, newer
/// source sequence wins) against the stage.
fn stage_post(
    conn: &Connection,
    generation: i64,
    n: &NotificationWire,
    sequence: i64,
) -> Result<(), Error> {
    let t = &n.target;
    let tombstoned = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_tombstones WHERE generation=?1 AND source_device_id=?2 AND notification_key=?3 AND lifetime=?4) OR EXISTS(SELECT 1 FROM notification_tombstones WHERE source_device_id=?2 AND notification_key=?3 AND lifetime=?4)",
            params![generation, t.source_device_id, t.notification_key, t.lifetime],
            |r| r.get::<_, bool>(0),
        )?;
    if tombstoned {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO projection_notifications(generation,source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,removed,source_sequence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,0,?) ON CONFLICT(generation,source_device_id,notification_key) DO UPDATE SET lifetime=excluded.lifetime,instance=excluded.instance,package_name=excluded.package_name,app_name=excluded.app_name,app_icon_png_base64=excluded.app_icon_png_base64,title=excluded.title,text=excluded.text,category=excluded.category,posted_at=excluded.posted_at,dismissible=excluded.dismissible,removed=0,source_sequence=excluded.source_sequence WHERE excluded.source_sequence>projection_notifications.source_sequence",
        params![generation, t.source_device_id, t.notification_key, t.lifetime, n.instance, n.package_name, n.app_name, n.app_icon_png_base64, n.title, n.text, n.category, n.posted_at, n.dismissible, sequence],
    )?;
    Ok(())
}

/// Mirrors `notifications::remove_applied` against the stage.
pub(super) fn stage_removal(
    conn: &Connection,
    generation: i64,
    t: &NotificationTarget,
    sequence: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO projection_tombstones(generation,source_device_id,notification_key,lifetime,source_sequence) VALUES(?,?,?,?,?) ON CONFLICT(generation,source_device_id,notification_key,lifetime) DO UPDATE SET source_sequence=MAX(projection_tombstones.source_sequence,excluded.source_sequence)",
        params![generation, t.source_device_id, t.notification_key, t.lifetime, sequence],
    )?;
    conn.execute(
        "UPDATE projection_notifications SET removed=1,title='',text='',app_icon_png_base64=NULL,source_sequence=? WHERE generation=? AND source_device_id=? AND notification_key=? AND lifetime=? AND source_sequence<=?",
        params![sequence, generation, t.source_device_id, t.notification_key, t.lifetime, sequence],
    )?;
    Ok(())
}

/// Moves every staged book and contact that names a succeeded owner to that owner's terminal
/// successor, so the promotion fences and filters judge it under the owner that now holds the book.
/// Staging applies this already; it covers a succession learned after the record was staged. The
/// named body of a staged book is kept, so promotion can still tell a book inherited here from an
/// own book. Deletions are never retargeted: a predecessor's deletion has no successor authority.
fn retarget_succeeded_owners(conn: &Connection, generation: i64) -> Result<(), Error> {
    let owners: Vec<String> = conn
        .prepare(
            "SELECT owner_device_id FROM projection_books WHERE generation=?1 UNION SELECT publication_owner FROM projection_contacts WHERE generation=?1 AND publication_owner IS NOT NULL",
        )?
        .query_map([generation], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for owner in owners {
        let terminal = contacts::terminal_owner(conn, &owner)?;
        if terminal == owner {
            continue;
        }
        let ids = params![generation, owner, terminal];
        conn.execute(
            "UPDATE projection_books SET owner_device_id=?3 WHERE generation=?1 AND owner_device_id=?2",
            ids,
        )?;
        conn.execute(
            "UPDATE projection_contacts SET publication_owner=?3 WHERE generation=?1 AND publication_owner=?2",
            ids,
        )?;
    }
    Ok(())
}

/// Reconciles remote-owned compactable rows against the complete stage (caller's
/// transaction). Absent remote rows are removed; staged rows merge through the live gates so a
/// snapshot can never roll a revision, generation or source sequence back.
/// Vault-wide deletions retained by this snapshot take effect here, whatever the record order.
/// Each staged fence joins the live fence table, and a live book it covers is removed as a live
/// deletion would remove it. Staged books and contacts it covers are dropped before the rest of
/// promotion reads them. Contacts are filtered first, while their staged book rows still exist.
fn promote_deletions(conn: &Connection, generation: i64, me: &str) -> Result<(), Error> {
    // Staging ignores records of this device's own book and of a succeeded owner, as live apply
    // does. Those can never apply later either, so every step below sees only applicable records.
    // A succession learned after staging therefore cannot move a predecessor's deletion onto the
    // local inherited book.
    conn.execute(
        "DELETE FROM projection_deleted_books WHERE generation=?1 AND (owner_device_id=?2 OR EXISTS(SELECT 1 FROM device_successions s WHERE s.predecessor=projection_deleted_books.owner_device_id))",
        params![generation, me],
    )?;
    conn.execute(
        "DELETE FROM projection_deleted_members WHERE generation=?1 AND (owner_device_id=?2 OR EXISTS(SELECT 1 FROM device_successions s WHERE s.predecessor=projection_deleted_members.owner_device_id))",
        params![generation, me],
    )?;
    // A different owner blocks the fence unless that owner's book is itself fenced in this
    // snapshot; this permits a reused id to retain both owners' fences.
    conn.execute(
        "INSERT INTO deleted_contact_books(book_id,owner_device_id,generation,deleted_at_ms) SELECT d.book_id,d.owner_device_id,d.book_generation,d.deleted_at_ms FROM projection_deleted_books d WHERE d.generation=?1 AND d.owner_device_id<>?2 AND NOT EXISTS(SELECT 1 FROM projection_books b WHERE b.generation=d.generation AND b.book_id=d.book_id AND b.owner_device_id<>d.owner_device_id AND NOT EXISTS(SELECT 1 FROM projection_deleted_books f WHERE f.generation=b.generation AND f.book_id=b.book_id AND f.owner_device_id=b.owner_device_id AND f.book_generation>=b.book_generation)) AND NOT EXISTS(SELECT 1 FROM contact_books c WHERE c.id=d.book_id AND c.owner_device_id<>d.owner_device_id AND NOT EXISTS(SELECT 1 FROM projection_deleted_books f WHERE f.generation=d.generation AND f.book_id=c.id AND f.owner_device_id=c.owner_device_id AND f.book_generation>=c.generation)) ON CONFLICT(book_id,owner_device_id) DO UPDATE SET generation=excluded.generation,deleted_at_ms=excluded.deleted_at_ms WHERE excluded.generation>deleted_contact_books.generation",
        params![generation, me],
    )?;
    // Staged-only covered contacts owe their members before any covered row below is removed.
    contact_book_deletion::capture_staged_completion(conn, generation)?;
    let covered: Vec<(String, String, i64)> = conn
        .prepare("SELECT d.book_id,d.owner_device_id,d.book_generation FROM projection_deleted_books d JOIN contact_books b ON b.id=d.book_id AND b.owner_device_id=d.owner_device_id WHERE d.generation=?")?
        .query_map([generation], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (book_id, owner, book_generation) in covered {
        contact_book_deletion::capture_completion(conn, &book_id, &owner, book_generation)?;
        contact_book_deletion::remove_covered_contacts(conn, &book_id, &owner, book_generation)?;
    }
    let books: Vec<String> = conn
        .prepare("SELECT c.id FROM contact_books c JOIN projection_deleted_books d ON d.generation=?1 AND d.book_id=c.id AND d.owner_device_id=c.owner_device_id WHERE c.generation<=d.book_generation AND NOT EXISTS(SELECT 1 FROM contacts x WHERE x.book_id=c.id)")?
        .query_map([generation], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for book_id in &books {
        contact_book_deletion::remove_local_book(conn, book_id)?;
    }
    conn.execute(
        "INSERT INTO deleted_contact_members(book_id,contact_id,owner_device_id,generation) SELECT d.book_id,d.contact_id,d.owner_device_id,d.book_generation FROM projection_deleted_members d WHERE d.generation=? AND NOT EXISTS(SELECT 1 FROM deleted_contact_books f WHERE f.book_id=d.book_id AND f.owner_device_id=d.owner_device_id AND f.generation>=d.book_generation) AND NOT EXISTS(SELECT 1 FROM projection_books b WHERE b.generation=d.generation AND b.book_id=d.book_id AND b.owner_device_id<>d.owner_device_id) AND NOT EXISTS(SELECT 1 FROM contact_books b WHERE b.id=d.book_id AND b.owner_device_id<>d.owner_device_id) ON CONFLICT(book_id,contact_id,owner_device_id) DO UPDATE SET generation=MAX(generation,excluded.generation)",
        [generation],
    )?;
    conn.execute(
        "DELETE FROM deleted_contact_members WHERE EXISTS(SELECT 1 FROM deleted_contact_books f WHERE f.book_id=deleted_contact_members.book_id AND f.owner_device_id=deleted_contact_members.owner_device_id AND f.generation>=deleted_contact_members.generation)",
        [],
    )?;
    conn.execute(
        "DELETE FROM projection_contacts WHERE generation=?1 AND (EXISTS(SELECT 1 FROM deleted_contact_books d WHERE d.book_id=projection_contacts.book_id AND d.owner_device_id=projection_contacts.publication_owner AND d.generation>=projection_contacts.publication_generation) OR EXISTS(SELECT 1 FROM deleted_contact_members d WHERE d.book_id=projection_contacts.book_id AND d.contact_id=projection_contacts.contact_id AND d.owner_device_id=projection_contacts.publication_owner AND d.generation>=projection_contacts.publication_generation))",
        [generation],
    )?;
    conn.execute(
        "DELETE FROM projection_books WHERE generation=?1 AND EXISTS(SELECT 1 FROM deleted_contact_books d WHERE d.book_id=projection_books.book_id AND d.owner_device_id=projection_books.owner_device_id AND d.generation>=projection_books.book_generation)",
        [generation],
    )?;
    Ok(())
}

fn promote(
    conn: &Connection,
    ctx: &Ctx,
    generation: i64,
    high_water: i64,
    me: &str,
) -> Result<(), Error> {
    retarget_succeeded_owners(conn, generation)?;
    // Stored books named by a succeeded owner move first, so the stage is applied over them.
    crate::device_succession::move_stale_book_owners(conn)?;
    promote_contact_books(conn, generation, me)?;
    // A staged book or contact may name a succeeded owner; it moves to the terminal successor as
    // live succession moves it, so a later deletion of that successor's book matches it.
    crate::device_succession::move_stale_book_owners(conn)?;
    promote_contact_photos(conn, generation)?;
    promote_notifications(conn, generation, me)?;
    promote_rcs_state(conn, ctx, generation, high_water)?;
    promote_stale_filters_and_pins(conn, generation, me, high_water)?;
    promote_stale_folders(conn, generation, me, high_water)?;
    promote_sender_lists(conn, generation, me)?;
    promote_folder_rows(conn, generation)?;
    promote_pin_rows(conn, generation)?;
    promote_nickname_rows(conn, generation)?;
    promote_tone_rows(conn, generation, me, high_water)?;
    promote_notification_preferences(conn, generation)?;
    promote_filter_rows(conn, generation)?;
    finish_promotion(conn, generation)
}

/// Replaces contact books, contacts and deletions with the staged ones (`promote` steps 1-3).
fn promote_contact_books(conn: &Connection, generation: i64, me: &str) -> Result<(), Error> {
    // A NULL-provenance contact is judged by its book as it stood before this promotion.
    conn.execute("DROP TABLE IF EXISTS temp.prior_book_generations", [])?;
    conn.execute(
        "CREATE TEMP TABLE prior_book_generations AS SELECT id,generation FROM contact_books",
        [],
    )?;
    promote_deletions(conn, generation, me)?;
    // Contact books owned elsewhere; deleting a book cascades to its contacts. "Own" is judged by
    // the named owner, so a book this device inherited is still promoted and normalised below.
    conn.execute(
        "DELETE FROM contact_books WHERE owner_device_id!=?1 AND NOT EXISTS(SELECT 1 FROM projection_books s WHERE s.generation=?2 AND s.book_id=contact_books.id)",
        params![me, generation],
    )?;
    conn.execute(
        "INSERT INTO contact_books(id,owner_device_id,generation,state,body,forgotten) SELECT book_id,owner_device_id,book_generation,state,body,0 FROM projection_books WHERE generation=?2 AND json_extract(body,'$.owner_device_id')!=?1 ON CONFLICT(id) DO UPDATE SET generation=excluded.generation,state=excluded.state,body=excluded.body WHERE contact_books.owner_device_id=excluded.owner_device_id AND (excluded.generation>contact_books.generation OR (excluded.generation=contact_books.generation AND contact_books.state!='retired' AND CAST(COALESCE(json_extract(excluded.body,'$.state_revision'),'0') AS INTEGER)>=CAST(COALESCE(json_extract(contact_books.body,'$.state_revision'),'0') AS INTEGER)))",
        params![me, generation],
    )?;
    // A replaced book never regains contacts: its live staged contacts are dropped, so the next
    // statement also removes their live rows. Removals keep their restore data.
    conn.execute(
        &format!(
            "DELETE FROM projection_contacts WHERE generation=?1 AND deleted_at IS NULL AND book_id IN (SELECT book_id FROM projection_books WHERE generation=?1 AND {})",
            contacts::REPLACED_BOOK_SQL
        ),
        [generation],
    )?;
    conn.execute(
        "DELETE FROM contacts WHERE book_id IN (SELECT id FROM contact_books WHERE owner_device_id!=?1) AND NOT EXISTS(SELECT 1 FROM projection_contacts s WHERE s.generation=?2 AND s.book_id=contacts.book_id AND s.contact_id=contacts.id)",
        params![me, generation],
    )?;
    conn.execute(
        &format!(
            "INSERT INTO contacts(id,book_id,revision,body,deleted_at,publication_owner,publication_generation) SELECT s.contact_id,s.book_id,s.revision,s.body,s.deleted_at,s.publication_owner,s.publication_generation FROM projection_contacts s JOIN contact_books b ON b.id=s.book_id LEFT JOIN projection_books pb ON pb.generation=s.generation AND pb.book_id=s.book_id WHERE s.generation=?2 AND COALESCE(json_extract(pb.body,'$.owner_device_id'),b.owner_device_id)!=?1 ON CONFLICT(book_id,id) DO UPDATE SET revision=CASE WHEN excluded.revision>contacts.revision THEN excluded.revision ELSE contacts.revision END,body=CASE WHEN excluded.revision>contacts.revision THEN excluded.body ELSE contacts.body END,deleted_at=CASE WHEN excluded.revision>contacts.revision THEN excluded.deleted_at ELSE contacts.deleted_at END,publication_owner=excluded.publication_owner,publication_generation={} WHERE excluded.revision>=contacts.revision",
            contacts::publication_generation_merge(
                "contacts",
                "(SELECT generation FROM prior_book_generations WHERE id=excluded.book_id)"
            )
        ),
        params![me, generation],
    )?;
    conn.execute("DROP TABLE temp.prior_book_generations", [])?;
    Ok(())
}

/// Syncs photo holders of the promoted contacts, then drops orphaned contact references.
fn promote_contact_photos(conn: &Connection, generation: i64) -> Result<(), Error> {
    // Photo holders follow the stored rows, exactly as after a live apply.
    let mut after = (String::new(), String::new());
    loop {
        let page: Vec<(String, String)> = conn
            .prepare(
                "SELECT book_id,contact_id FROM projection_contacts WHERE generation=? AND (book_id,contact_id)>(?,?) ORDER BY book_id,contact_id LIMIT ?",
            )?
            .query_map(params![generation, after.0, after.1, PROMOTE_PAGE], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?;
        let Some(last) = page.last().cloned() else {
            break;
        };
        for (book_id, contact_id) in &page {
            contact_media::sync_contact(conn, book_id, contact_id)?;
        }
        after = last;
    }
    conn.execute(
        "DELETE FROM contact_photo_references WHERE holder_kind='contact' AND NOT EXISTS(SELECT 1 FROM contacts c WHERE c.book_id=contact_photo_references.book_id AND c.id=contact_photo_references.holder_id)",
        [],
    )?;
    Ok(())
}

/// Applies notifications, tombstones, dismissals and app filters from other sources.
fn promote_notifications(conn: &Connection, generation: i64, me: &str) -> Result<(), Error> {
    // Notifications from other sources. Tombstones only accumulate (a lifetime never returns).
    // A row still produced by a retained legacy record that was applied by promotion stays
    // unless a staged tombstone for its lifetime is at least as new.
    conn.execute(
        "DELETE FROM notifications WHERE source_device_id!=?1 AND NOT EXISTS(SELECT 1 FROM projection_notifications s WHERE s.generation=?2 AND s.source_device_id=notifications.source_device_id AND s.notification_key=notifications.notification_key)
           AND NOT (EXISTS(SELECT 1 FROM projection_legacy_retained l WHERE l.generation=?2 AND l.producer_device_id=notifications.source_device_id AND l.producer_sequence=notifications.source_sequence
                  AND EXISTS(SELECT 1 FROM journal j WHERE j.cursor=l.cursor AND j.status='applied'))
                AND NOT EXISTS(SELECT 1 FROM projection_tombstones t WHERE t.generation=?2 AND t.source_device_id=notifications.source_device_id AND t.notification_key=notifications.notification_key AND t.lifetime=notifications.lifetime AND t.source_sequence>=notifications.source_sequence))",
        params![me, generation],
    )?;
    conn.execute(
        "INSERT INTO notification_tombstones(source_device_id,notification_key,lifetime,source_sequence) SELECT source_device_id,notification_key,lifetime,source_sequence FROM projection_tombstones WHERE generation=?2 AND source_device_id!=?1 ON CONFLICT(source_device_id,notification_key,lifetime) DO UPDATE SET source_sequence=MAX(notification_tombstones.source_sequence,excluded.source_sequence)",
        params![me, generation],
    )?;
    conn.execute(
        "INSERT INTO notifications(source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,seen,removed,source_sequence) SELECT source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,0,removed,source_sequence FROM projection_notifications WHERE generation=?2 AND source_device_id!=?1 ON CONFLICT(source_device_id,notification_key) DO UPDATE SET seen=CASE WHEN notifications.lifetime=excluded.lifetime THEN notifications.seen ELSE 0 END,lifetime=excluded.lifetime,instance=excluded.instance,package_name=excluded.package_name,app_name=excluded.app_name,app_icon_png_base64=excluded.app_icon_png_base64,title=excluded.title,text=excluded.text,category=excluded.category,posted_at=excluded.posted_at,dismissible=excluded.dismissible,removed=excluded.removed,source_sequence=excluded.source_sequence WHERE excluded.source_sequence>notifications.source_sequence",
        params![me, generation],
    )?;
    conn.execute(
        "UPDATE notification_dismissals SET completed=1 WHERE completed=0 AND EXISTS(SELECT 1 FROM projection_tombstones t WHERE t.generation=? AND t.source_device_id=notification_dismissals.source_device_id AND t.notification_key=notification_dismissals.notification_key AND t.lifetime=notification_dismissals.lifetime)",
        params![generation],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO app_filters(source_device_id,package_name,app_name,muted) SELECT source_device_id,package_name,app_name,0 FROM projection_notifications WHERE generation=?2 AND source_device_id!=?1",
        params![me, generation],
    )?;
    notifications::prune_banners(conn)?;
    Ok(())
}

/// Applies RCS message status and conversation metadata, then releases snapshot origins.
fn promote_rcs_state(
    conn: &Connection,
    ctx: &Ctx,
    generation: i64,
    high_water: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO rcs_message_status(message_id,status_rank,rcs_reported) SELECT message_id,status_rank,rcs_reported FROM projection_rcs_message_status WHERE generation=? ON CONFLICT(message_id) DO UPDATE SET status_rank=MAX(rcs_message_status.status_rank,excluded.status_rank),rcs_reported=MAX(rcs_message_status.rcs_reported,excluded.rcs_reported) WHERE excluded.status_rank>rcs_message_status.status_rank OR excluded.rcs_reported>rcs_message_status.rcs_reported",
        [generation],
    )?;
    let reported: Vec<String> = conn.prepare(
        "SELECT DISTINCT m.conversation_id FROM projection_rcs_message_status p JOIN messages m ON m.id=p.message_id WHERE p.generation=? AND p.rcs_reported<>0",
    )?.query_map([generation], |row| row.get(0))?.collect::<Result<_, _>>()?;
    for id in reported {
        crate::conversation_merge::mark_rcs_reported(conn, crate::parse(&id)?)?;
    }
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projection_rcs_conversation_metadata WHERE generation=? AND exact_conversation_id=0)",
        [generation],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Error::Database);
    }
    conn.execute(
        "INSERT INTO rcs_conversation_metadata(conversation_id,transport,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence) SELECT s.conversation_id,'rcs',s.rcs_encryption,s.rcs_history_gap,s.logical_revision,s.writer_device_id,s.producer_device_id,s.source_sequence FROM projection_rcs_conversation_metadata s WHERE s.generation=? ON CONFLICT(conversation_id) DO UPDATE SET rcs_encryption=excluded.rcs_encryption,rcs_history_gap=excluded.rcs_history_gap,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,producer_device_id=excluded.producer_device_id,source_sequence=excluded.source_sequence WHERE excluded.logical_revision>rcs_conversation_metadata.logical_revision OR (excluded.logical_revision=rcs_conversation_metadata.logical_revision AND excluded.writer_device_id>rcs_conversation_metadata.writer_device_id)",
        [generation],
    )?;
    let has_metadata: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projection_rcs_conversation_metadata WHERE generation=?)",
        [generation],
        |row| row.get(0),
    )?;
    if has_metadata {
        crate::set_meta(conn, "conversation_merge_dirty", "1")?;
    }
    release_promoted_snapshot_origins(conn, ctx, generation, high_water)?;
    Ok(())
}

/// Removes app filters and conversation pins the staged snapshot does not cover.
fn promote_stale_filters_and_pins(
    conn: &Connection,
    generation: i64,
    me: &str,
    high_water: i64,
) -> Result<(), Error> {
    // App filters (any source, any writer). This device's own write is kept while there is
    // no proof the snapshot covers it: its outbox row's echo is not journaled at or below the
    // high-water (unsent, or accepted after the snapshot was taken). A write still produced by
    // a retained legacy record that was applied by promotion is kept too.
    conn.execute(
        "DELETE FROM app_filters WHERE logical_revision>0
           AND NOT EXISTS(SELECT 1 FROM projection_filters s WHERE s.generation=?2 AND s.source_device_id=app_filters.source_device_id AND s.package_name=app_filters.package_name)
           AND NOT EXISTS(SELECT 1 FROM projection_legacy_retained l WHERE l.generation=?2 AND l.producer_device_id=app_filters.producer_device_id AND l.producer_sequence=app_filters.source_sequence
                AND EXISTS(SELECT 1 FROM journal j WHERE j.cursor=l.cursor AND j.status='applied'))
           AND NOT (app_filters.producer_device_id=?1 AND EXISTS(SELECT 1 FROM outbox o WHERE o.seq=app_filters.source_sequence
                AND NOT EXISTS(SELECT 1 FROM journal j WHERE j.envelope_id=o.envelope_id AND j.cursor<=?3)))",
        params![me, generation, high_water],
    )?;
    conn.execute(
        "DELETE FROM conversation_pins WHERE logical_revision>0
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_pins s WHERE s.generation=?2 AND s.conversation_id=conversation_pins.conversation_id)
           AND NOT EXISTS(SELECT 1 FROM projection_legacy_retained l WHERE l.generation=?2 AND l.producer_device_id=conversation_pins.producer_device_id AND l.producer_sequence=conversation_pins.source_sequence
                AND EXISTS(SELECT 1 FROM journal j WHERE j.cursor=l.cursor AND j.status='applied'))
           AND NOT (conversation_pins.producer_device_id=?1 AND EXISTS(SELECT 1 FROM outbox o WHERE o.seq=conversation_pins.source_sequence
                AND NOT EXISTS(SELECT 1 FROM journal j WHERE j.envelope_id=o.envelope_id AND j.cursor<=?3)))",
        params![me, generation, high_water],
    )?;
    conn.execute(
        "DELETE FROM conversation_nicknames WHERE logical_revision>0
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_nicknames s WHERE s.generation=?2 AND s.conversation_id=conversation_nicknames.conversation_id)
           AND NOT EXISTS(SELECT 1 FROM projection_legacy_retained l WHERE l.generation=?2 AND l.producer_device_id=conversation_nicknames.producer_device_id AND l.producer_sequence=conversation_nicknames.source_sequence
                AND EXISTS(SELECT 1 FROM journal j WHERE j.cursor=l.cursor AND j.status='applied'))
           AND NOT (conversation_nicknames.producer_device_id=?1 AND EXISTS(SELECT 1 FROM outbox o WHERE o.seq=conversation_nicknames.source_sequence
                AND NOT EXISTS(SELECT 1 FROM journal j WHERE j.envelope_id=o.envelope_id AND j.cursor<=?3)))",
        params![me, generation, high_water],
    )?;
    Ok(())
}

/// Removes conversation folders the staged snapshot does not cover.
fn promote_stale_folders(
    conn: &Connection,
    generation: i64,
    me: &str,
    high_water: i64,
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM conversation_folders WHERE logical_revision>0
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_folders s WHERE s.generation=?2 AND s.conversation_id=conversation_folders.conversation_id)
           AND NOT EXISTS(SELECT 1 FROM projection_legacy_retained l WHERE l.generation=?2 AND l.producer_device_id=conversation_folders.producer_device_id AND l.producer_sequence=conversation_folders.source_sequence AND EXISTS(SELECT 1 FROM journal j WHERE j.cursor=l.cursor AND j.status='applied'))
           AND NOT (conversation_folders.producer_device_id=?1 AND EXISTS(SELECT 1 FROM outbox o WHERE o.seq=conversation_folders.source_sequence AND NOT EXISTS(SELECT 1 FROM journal j WHERE j.envelope_id=o.envelope_id AND j.cursor<=?3)))",
        params![me, generation, high_water],
    )?;
    Ok(())
}

/// Replaces remote sender blocklists and unblock requests with the staged ones.
fn promote_sender_lists(conn: &Connection, generation: i64, me: &str) -> Result<(), Error> {
    // This device's own list is republished from the phone; never drop it on promotion.
    conn.execute("DELETE FROM sender_blocklists WHERE producer_device_id<>?2 AND NOT EXISTS(SELECT 1 FROM projection_sender_blocklists s WHERE s.generation=?1 AND s.producer_device_id=sender_blocklists.producer_device_id)", params![generation, me])?;
    conn.execute("INSERT INTO sender_blocklists(producer_device_id,numbers,can_unblock,logical_revision,writer_device_id,source_sequence) SELECT producer_device_id,numbers,can_unblock,logical_revision,writer_device_id,source_sequence FROM projection_sender_blocklists WHERE generation=? ON CONFLICT(producer_device_id) DO UPDATE SET numbers=excluded.numbers,can_unblock=excluded.can_unblock,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,source_sequence=excluded.source_sequence WHERE excluded.logical_revision>sender_blocklists.logical_revision OR (excluded.logical_revision=sender_blocklists.logical_revision AND excluded.writer_device_id>sender_blocklists.writer_device_id)", [generation])?;
    conn.execute("DELETE FROM sender_unblock_requests WHERE historical=1 AND NOT EXISTS(SELECT 1 FROM projection_sender_unblock_requests s WHERE s.generation=? AND s.request_id=sender_unblock_requests.request_id)", [generation])?;
    conn.execute("INSERT INTO sender_unblock_requests(request_id,conversation_id,target_device_id,numbers,status,historical,created_at_ms) SELECT s.request_id,COALESCE(m.target_id,s.conversation_id),s.target_device_id,s.numbers,s.status,1,s.created_at_ms FROM projection_sender_unblock_requests s LEFT JOIN conversation_merges m ON m.source_id=s.conversation_id WHERE s.generation=? ON CONFLICT(request_id) DO UPDATE SET status=excluded.status WHERE sender_unblock_requests.status='pending' AND excluded.status<>'pending'", [generation])?;
    Ok(())
}

/// Applies staged conversation folders through the live last-writer-wins gate.
fn promote_folder_rows(conn: &Connection, generation: i64) -> Result<(), Error> {
    let mut after_folder = String::new();
    loop {
        type FolderRow = (String, String, Option<i64>, i64, String, i64, String);
        let page: Vec<FolderRow> = conn.prepare("SELECT conversation_id,folder,archived_through_ms,source_sequence,producer_device_id,logical_revision,writer_device_id FROM projection_conversation_folders WHERE generation=? AND conversation_id>? ORDER BY conversation_id LIMIT ?")?.query_map(params![generation, after_folder, PROMOTE_PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?.collect::<Result<_, _>>()?;
        let Some(last) = page.last() else {
            break;
        };
        after_folder = last.0.clone();
        for (conversation_id, folder, archived_through_ms, sequence, producer, revision, writer) in
            page
        {
            let conversation_id = crate::parse(&conversation_id)?;
            let folder = crate::ConversationFolder::from_db(&folder)?;
            let revision = u64::try_from(revision).map_err(|_| Error::Database)?;
            if !conversation_folders::valid_event(
                conversation_id,
                folder,
                archived_through_ms,
                revision,
                &writer,
                &producer,
            ) {
                continue;
            }
            let sequence = u64::try_from(sequence).map_err(|_| Error::Database)?;
            conversation_folders::apply(
                conn,
                conversation_id,
                folder,
                archived_through_ms,
                revision,
                &writer,
                &producer,
                sequence,
            )?;
        }
    }
    Ok(())
}

/// Applies staged conversation pins through the live last-writer-wins gate.
fn promote_pin_rows(conn: &Connection, generation: i64) -> Result<(), Error> {
    let mut after_pin = String::new();
    loop {
        let page: Vec<(String, bool, i64, String, i64, String)> = conn.prepare("SELECT conversation_id,pinned,source_sequence,producer_device_id,logical_revision,writer_device_id FROM projection_conversation_pins WHERE generation=? AND conversation_id>? ORDER BY conversation_id LIMIT ?")?.query_map(params![generation, after_pin, PROMOTE_PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?;
        let Some(last) = page.last() else {
            break;
        };
        after_pin = last.0.clone();
        for (conversation_id, pinned, sequence, producer, revision, writer) in page {
            conversation_pinning::apply(
                conn,
                crate::parse(&conversation_id)?,
                pinned,
                u64::try_from(revision).map_err(|_| Error::Database)?,
                &writer,
                &producer,
                u64::try_from(sequence).map_err(|_| Error::Database)?,
            )?;
        }
    }
    Ok(())
}

/// Applies staged conversation nicknames through the live last-writer-wins gate.
fn promote_nickname_rows(conn: &Connection, generation: i64) -> Result<(), Error> {
    let mut after_nickname = String::new();
    loop {
        let page: Vec<(String, Option<String>, i64, String, i64, String)> = conn.prepare("SELECT conversation_id,nickname,source_sequence,producer_device_id,logical_revision,writer_device_id FROM projection_conversation_nicknames WHERE generation=? AND conversation_id>? ORDER BY conversation_id LIMIT ?")?.query_map(params![generation, after_nickname, PROMOTE_PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?;
        let Some(last) = page.last() else {
            break;
        };
        after_nickname = last.0.clone();
        for (conversation_id, nickname, sequence, producer, revision, writer) in page {
            conversation_nicknames::apply(
                conn,
                crate::parse(&conversation_id)?,
                nickname.as_deref(),
                u64::try_from(revision).map_err(|_| Error::Database)?,
                &writer,
                &producer,
                u64::try_from(sequence).map_err(|_| Error::Database)?,
            )?;
        }
    }
    Ok(())
}

/// Removes unproven conversation tones, then applies staged ones.
fn promote_tone_rows(
    conn: &Connection,
    generation: i64,
    me: &str,
    high_water: i64,
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM conversation_tones WHERE logical_revision>0
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_tones s WHERE s.generation=?2 AND s.seed=conversation_tones.seed)
           AND NOT EXISTS(SELECT 1 FROM projection_legacy_retained l WHERE l.generation=?2 AND l.producer_device_id=conversation_tones.producer_device_id AND l.producer_sequence=conversation_tones.source_sequence
                AND EXISTS(SELECT 1 FROM journal j WHERE j.cursor=l.cursor AND j.status='applied'))
           AND NOT (conversation_tones.producer_device_id=?1 AND EXISTS(SELECT 1 FROM outbox o WHERE o.seq=conversation_tones.source_sequence
                AND NOT EXISTS(SELECT 1 FROM journal j WHERE j.envelope_id=o.envelope_id AND j.cursor<=?3)))",
        params![me, generation, high_water],
    )?;
    let mut after_tone = String::new();
    loop {
        let page: Vec<(String, Option<u8>, i64, String, i64, String)> = conn.prepare("SELECT seed,palette_index,source_sequence,producer_device_id,logical_revision,writer_device_id FROM projection_conversation_tones WHERE generation=? AND seed>? ORDER BY seed LIMIT ?")?.query_map(params![generation, after_tone, PROMOTE_PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?;
        let Some(last) = page.last() else {
            break;
        };
        after_tone = last.0.clone();
        for (seed, palette_index, sequence, producer, revision, writer) in page {
            conversation_tones::apply(
                conn,
                &seed,
                palette_index,
                u64::try_from(revision).map_err(|_| Error::Database)?,
                &writer,
                &producer,
                u64::try_from(sequence).map_err(|_| Error::Database)?,
            )?;
        }
    }
    Ok(())
}

/// Applies the staged notification preferences through the live gate.
fn promote_notification_preferences(conn: &Connection, generation: i64) -> Result<(), Error> {
    // Preferences have no deletion semantics: a snapshot that omits them cannot prove an older
    // value was removed (for example, a pre-compaction event is absent from retained records).
    type StagedNotificationPreferences = (bool, bool, String, bool, bool, i64, String, i64, String);
    let staged: Option<StagedNotificationPreferences> = conn.query_row("SELECT message_banners,mirrored_banners,preview,mute_with_heads,show_source,source_sequence,producer_device_id,logical_revision,writer_device_id FROM projection_notification_preferences WHERE generation=?", params![generation], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?))).optional()?;
    if let Some((
        message_banners,
        mirrored_banners,
        preview,
        mute_with_heads,
        show_source,
        sequence,
        producer,
        revision,
        writer,
    )) = staged
    {
        notification_preferences::apply(
            conn,
            &crate::NotificationPreferences {
                message_banners,
                mirrored_banners,
                preview: notification_preferences::preview_from_code(&preview)?,
                mute_with_heads,
                show_source: if preview == "full" {
                    false
                } else {
                    show_source
                },
            },
            u64::try_from(revision).map_err(|_| Error::Database)?,
            &writer,
            &producer,
            u64::try_from(sequence).map_err(|_| Error::Database)?,
        )?;
    }
    Ok(())
}

/// Applies staged app filters through the live gate, with their mute side effects.
fn promote_filter_rows(conn: &Connection, generation: i64) -> Result<(), Error> {
    let mut after = (String::new(), String::new());
    loop {
        type Row = (String, String, String, bool, i64, String, i64, String);
        let page: Vec<Row> = conn
            .prepare(
                "SELECT source_device_id,package_name,app_name,muted,source_sequence,producer_device_id,logical_revision,writer_device_id FROM projection_filters WHERE generation=? AND (source_device_id,package_name)>(?,?) ORDER BY source_device_id,package_name LIMIT ?",
            )?
            .query_map(params![generation, after.0, after.1, PROMOTE_PAGE], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        let Some(last) = page.last() else {
            break;
        };
        after = (last.0.clone(), last.1.clone());
        for (source, package, app_name, muted, sequence, producer, revision, writer) in page {
            let u = |v: i64| u64::try_from(v).map_err(|_| Error::Database);
            // Same LWW (and mute side effects) as a live filter event.
            notifications::apply_filter(
                conn,
                &AppFilter {
                    source_device_id: source,
                    package_name: package,
                    app_name,
                    muted,
                },
                u(revision)?,
                &writer,
                &producer,
                u(sequence)?,
            )?;
        }
    }
    Ok(())
}

/// Marks the generation promoted and supersedes the previous one.
fn finish_promotion(conn: &Connection, generation: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE projection_generations SET state='superseded' WHERE state='promoted' AND generation!=?",
        params![generation],
    )?;
    conn.execute(
        "UPDATE projection_generations SET state='promoted',reason=NULL WHERE generation=?",
        params![generation],
    )?;
    conn.execute("DELETE FROM metadata WHERE k=?", [REPAIR_LATCH])?;
    Ok(())
}

fn release_promoted_snapshot_origins(
    conn: &Connection,
    ctx: &Ctx,
    generation: i64,
    high_water: i64,
) -> Result<(), Error> {
    let retained = "SELECT cursor FROM projection_retained WHERE generation=?1 UNION SELECT cursor FROM projection_legacy_retained WHERE generation=?1";
    conn.execute(
        &format!("DELETE FROM metadata WHERE k IN (SELECT ?2 || cursor FROM ({retained}))"),
        params![generation, SNAPSHOT_IMPORT_ORIGIN_PREFIX],
    )?;
    conn.execute(
        &format!("UPDATE journal SET reason=NULL WHERE reason=?2 AND cursor IN ({retained})"),
        params![generation, RCS_ISOLATED_REASON],
    )?;

    // Omitted RCS events retain the established origin fence: unlike contacts, their historical
    // facts are not proven absent merely because a newer compacted snapshot omitted the cursor.
    // Immutable journal bytes let us release only authenticated compactable contact origins.
    let omitted_contacts = {
        let mut query =
            conn.prepare("SELECT cursor,wire FROM journal WHERE cursor<=? AND reason=?")?;
        query
            .query_map(params![high_water, RCS_ISOLATED_REASON], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(_, wire)| compactable(wire) && is_authenticated_contact(ctx, wire))
            .map(|(cursor, _)| cursor)
            .collect::<Vec<_>>()
    };
    for cursor in omitted_contacts {
        release_snapshot_origin_at_cursor(conn, cursor)?;
    }
    Ok(())
}

const RCS_METADATA_SCAN_PREFIX: &str = "rcs_metadata_supersede_scan:";

/// Revisit rows skipped while epoch keys were unavailable.
pub(crate) fn reset_rcs_metadata_supersede_scan(conn: &Connection) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM metadata WHERE k GLOB ?",
        [format!("{RCS_METADATA_SCAN_PREFIX}*")],
    )?;
    Ok(())
}

/// Whether the supersede scan has unfinished work for the promoted generation: its done latch is
/// absent and an eligible row lies above the persisted position. This is a bounded existence check
/// on the same predicate the scan reads, so no wire is decrypted.
pub(crate) fn has_rcs_metadata_supersede_work(conn: &Connection) -> Result<bool, Error> {
    let Some(projection) = Suppression::load(conn)? else {
        return Ok(false);
    };
    Ok(projection.state == "promoted"
        && crate::get_meta(
            conn,
            &format!("{RCS_METADATA_SCAN_PREFIX}{}", projection.generation),
        )?
        .as_deref()
            != Some("done"))
}

pub(crate) fn supersede_scan_pending(conn: &Connection) -> Result<bool, Error> {
    let Some(projection) = Suppression::load(conn)? else {
        return Ok(false);
    };
    if projection.state != "promoted" {
        return Ok(false);
    }
    let progress = crate::get_meta(
        conn,
        &format!("{RCS_METADATA_SCAN_PREFIX}{}", projection.generation),
    )?;
    if progress.as_deref() == Some("done") {
        return Ok(false);
    }
    let after = progress
        .map(|value| value.parse::<i64>().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0);
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM journal j WHERE j.cursor>?1 AND j.cursor<=?2 AND j.status='pending' AND j.reason=?3 AND NOT EXISTS(SELECT 1 FROM projection_retained r WHERE r.generation=?4 AND r.cursor=j.cursor))",
        params![
            after,
            projection.high_water,
            RCS_ISOLATED_REASON,
            projection.generation
        ],
        |row| row.get(0),
    )?)
}

/// Release only authenticated omitted metadata for which promoted live state exists.
/// The savepoint makes a page atomic both standalone and inside apply_pending's transaction.
pub(crate) fn supersede_omitted_rcs_metadata(
    conn: &Connection,
    ctx: &Ctx,
    budget: usize,
) -> Result<u64, Error> {
    if budget == 0 {
        return Ok(0);
    }
    conn.execute_batch("SAVEPOINT rcs_metadata_supersede")?;
    let result = (|| {
        let Some(projection) = Suppression::load(conn)? else {
            return Ok(0);
        };
        if projection.state != "promoted" {
            return Ok(0);
        }
        let key = format!("{RCS_METADATA_SCAN_PREFIX}{}", projection.generation);
        let progress = crate::get_meta(conn, &key)?;
        if progress.as_deref() == Some("done") {
            return Ok(0);
        }
        let after = progress
            .map(|value| value.parse::<i64>().map_err(|_| Error::Database))
            .transpose()?
            .unwrap_or(0);
        let rows: Vec<(i64, Vec<u8>)> = {
            let mut query = conn.prepare(
                "SELECT LENGTH(j.wire),j.cursor,j.wire FROM journal j WHERE j.cursor>?1 AND j.cursor<=?2 AND j.status='pending' AND j.reason=?3 AND NOT EXISTS(SELECT 1 FROM projection_retained r WHERE r.generation=?4 AND r.cursor=j.cursor) ORDER BY j.cursor LIMIT ?5",
            )?;
            take_within_budget(
                query.query(params![
                    after,
                    projection.high_water,
                    RCS_ISOLATED_REASON,
                    projection.generation,
                    i64::try_from(budget).unwrap_or(i64::MAX)
                ])?,
                MAX_SNAPSHOT_PAGE_BYTES,
                |row| Ok((row.get(1)?, row.get(2)?)),
            )?
        };
        let mut superseded = 0;
        for (cursor, wire) in &rows {
            let Some(envelope) = parse_wire(wire) else {
                continue;
            };
            if envelope.vault_id != ctx.vault_id
                || envelope.purpose != EnvelopePurpose::Event
                || envelope.compaction.is_none()
            {
                continue;
            }
            let Ok(Opened::Payload(PrivatePayload::RcsConversationMetadata(metadata))) =
                open_payload(ctx, &envelope)
            else {
                continue;
            };
            let live: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?1)",
                [metadata.conversation_id.to_string()],
                |row| row.get(0),
            )?;
            if live {
                conn.execute(
                    "UPDATE journal SET status='duplicate',reason=? WHERE cursor=?",
                    params![SUPERSEDED_REASON, cursor],
                )?;
                release_snapshot_origin_at_cursor(conn, *cursor)?;
                superseded += 1;
            }
        }
        let next = rows
            .last()
            .map(|(cursor, _)| cursor.to_string())
            .unwrap_or_else(|| "done".to_owned());
        crate::set_meta(conn, &key, &next)?;
        Ok(superseded)
    })();
    match result {
        Ok(count) => {
            conn.execute_batch("RELEASE rcs_metadata_supersede")?;
            Ok(count)
        }
        Err(error) => {
            conn.execute_batch(
                "ROLLBACK TO rcs_metadata_supersede; RELEASE rcs_metadata_supersede",
            )?;
            Err(error)
        }
    }
}

/// Decides, for one pending journal row, whether the newest authoritative snapshot proved it
/// superseded. Loaded once per `apply_pending` batch (after `advance`).
pub(crate) struct Suppression {
    generation: i64,
    high_water: i64,
    state: String,
}
pub(crate) enum SuppressionDecision {
    Superseded,
    Defer,
}
impl Suppression {
    pub(crate) fn load(conn: &Connection) -> Result<Option<Self>, Error> {
        Ok(conn
            .query_row(
                "SELECT generation,high_water,state FROM projection_generations WHERE state IN ('draining','staging','promoted') ORDER BY generation DESC LIMIT 1",
                [],
                |r| {
                    Ok(Self {
                        generation: r.get(0)?,
                        high_water: r.get(1)?,
                        state: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Returns a final supersession decision, or `None` when the record may apply. Contact rows
    /// wait for projection promotion so their comparison never observes a partial stage.
    pub(crate) fn decision(
        &self,
        conn: &Connection,
        ctx: &Ctx,
        cursor: i64,
        wire: &[u8],
    ) -> Result<Option<SuppressionDecision>, Error> {
        if cursor > self.high_water || !compactable(wire) {
            return Ok(None);
        }
        // While draining, undrained snapshot rows are still in `snapshot_records`.
        let retained: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_retained WHERE generation=?1 AND cursor=?2) OR (?3 AND EXISTS(SELECT 1 FROM snapshot_records WHERE generation=?1 AND cursor=?2))",
            params![self.generation, cursor, self.state == "draining"],
            |r| r.get(0),
        )?;
        if retained {
            if self.state != "promoted" && is_authenticated_contact(ctx, wire) {
                return Ok(Some(SuppressionDecision::Defer));
            }
            return Ok(None);
        }
        if self.state != "promoted" {
            return Ok(if is_authenticated_contact(ctx, wire) {
                Some(SuppressionDecision::Defer)
            } else {
                Some(SuppressionDecision::Superseded)
            });
        }
        Ok(if newer_pending_contact(conn, ctx, wire)? {
            None
        } else {
            Some(SuppressionDecision::Superseded)
        })
    }
}

/// An authenticated contact revision that is newer than the retained version must apply after
/// promotion. Snapshot cursor omission alone cannot prove that this record was superseded.
/// Absence remains meaningful: without a retained prior revision, a purged terminal tombstone is
/// indistinguishable from an omitted contact record and keeps the established purge behavior.
fn newer_pending_contact(conn: &Connection, ctx: &Ctx, wire: &[u8]) -> Result<bool, Error> {
    let Some(envelope) = parse_wire(wire) else {
        return Ok(false);
    };
    let Ok(Opened::Payload(payload)) = open_payload(ctx, &envelope) else {
        return Ok(false);
    };
    let producer = envelope.producer_device_id.to_string();
    match payload {
        PrivatePayload::ContactBookState { book } => {
            let (Ok(id), Ok(revision)) = (
                contacts::req(&book, "id"),
                contacts::revision(&book, "generation"),
            ) else {
                return Ok(false);
            };
            live_book_supersedes(conn, id, &producer, revision, &book)
        }
        PrivatePayload::ContactUpserted { book, contact } => {
            let Ok(book_id) = contacts::req(&book, "id") else {
                return Ok(false);
            };
            let Ok((contact_id, revision, _)) = contacts::peer_contact(&contact, book_id) else {
                return Ok(false);
            };
            live_contact_older(conn, book_id, &contact_id, &producer, revision)
        }
        PrivatePayload::ContactRemoved {
            book_id,
            contact_id,
            tombstone,
        } => {
            let (Ok(tombstone_contact_id), Ok(revision)) = (
                contacts::req(&tombstone, "contact_id"),
                contacts::revision(&tombstone, "revision"),
            ) else {
                return Ok(false);
            };
            if tombstone_contact_id != contact_id {
                return Ok(false);
            }
            live_contact_older(conn, &book_id, &contact_id, &producer, revision)
        }
        _ => Ok(false),
    }
}

fn is_authenticated_contact(ctx: &Ctx, wire: &[u8]) -> bool {
    let Some(envelope) = parse_wire(wire) else {
        return false;
    };
    matches!(
        open_payload(ctx, &envelope),
        Ok(Opened::Payload(
            PrivatePayload::ContactBookState { .. }
                | PrivatePayload::ContactUpserted { .. }
                | PrivatePayload::ContactRemoved { .. }
                | PrivatePayload::ContactBookDeleted { .. }
                | PrivatePayload::ContactBookDeletedMember { .. }
        ))
    )
}

fn live_book_supersedes(
    conn: &Connection,
    book_id: &str,
    producer: &str,
    generation: i64,
    incoming: &Value,
) -> Result<bool, Error> {
    let stored: Option<(i64, String)> = conn
        .query_row(
            "SELECT generation,body FROM contact_books WHERE id=? AND owner_device_id=?",
            params![book_id, producer],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((stored_generation, body)) = stored else {
        return Ok(false);
    };
    let body: Value = serde_json::from_str(&body).map_err(|_| Error::Database)?;
    contacts::book_supersedes(stored_generation, &body, generation, incoming)
}

fn live_contact_older(
    conn: &Connection,
    book_id: &str,
    contact_id: &str,
    producer: &str,
    revision: i64,
) -> Result<bool, Error> {
    let older = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM contacts c JOIN contact_books b ON b.id=c.book_id WHERE c.book_id=? AND c.id=? AND b.owner_device_id=? AND c.revision<?)",
        params![book_id, contact_id, producer, revision],
        |row| row.get(0),
    )?;
    Ok(older)
}

fn collect_snapshot_origin_garbage(conn: &Connection) -> Result<(), Error> {
    let after = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [SNAPSHOT_ORIGIN_GC_POSITION],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| SNAPSHOT_IMPORT_ORIGIN_PREFIX.to_owned());
    let mut query =
        conn.prepare("SELECT k FROM metadata WHERE k>?1 AND k<?2 ORDER BY k LIMIT ?3")?;
    let keys = query
        .query_map(
            params![after, SNAPSHOT_IMPORT_ORIGIN_UPPER_BOUND, GC_BATCH],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() && after == SNAPSHOT_IMPORT_ORIGIN_PREFIX {
        return Ok(());
    }
    let next = keys
        .last()
        .cloned()
        .unwrap_or_else(|| SNAPSHOT_IMPORT_ORIGIN_PREFIX.to_owned());
    conn.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![SNAPSHOT_ORIGIN_GC_POSITION, next],
    )?;
    for key in keys {
        let Some(cursor) = key
            .strip_prefix(SNAPSHOT_IMPORT_ORIGIN_PREFIX)
            .and_then(|value| value.parse::<i64>().ok())
        else {
            continue;
        };
        let status = conn
            .query_row(
                "SELECT status FROM journal WHERE cursor=?",
                [cursor],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if status.as_deref() != Some("pending") {
            conn.execute("DELETE FROM metadata WHERE k=?", [key])?;
        }
    }
    Ok(())
}

const PROJECTION_STAGE_TABLES: &[&str] = &[
    "projection_books",
    "projection_contacts",
    "projection_deleted_members",
    "projection_deleted_books",
    "projection_covered_contacts",
    "projection_notifications",
    "projection_tombstones",
    "projection_filters",
    "projection_conversation_pins",
    "projection_conversation_nicknames",
    "projection_conversation_folders",
    "projection_sender_blocklists",
    "projection_sender_unblock_requests",
    "projection_conversation_tones",
    "projection_notification_preferences",
    "projection_rcs_message_status",
    "projection_rcs_conversation_metadata",
    "projection_legacy_retained",
];

pub(crate) fn has_active_advance(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projection_generations WHERE state IN ('draining','staging'))",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn has_garbage(conn: &Connection) -> Result<bool, Error> {
    let metadata_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='metadata')",
        [],
        |row| row.get(0),
    )?;
    if metadata_exists {
        let observed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM metadata m WHERE m.k GLOB ? AND NOT EXISTS(SELECT 1 FROM snapshot_generations s WHERE s.generation=CAST(m.v AS INTEGER)))",
            [format!("{SNAPSHOT_IMPORT_OBSERVED_PREFIX}*")],
            |row| row.get(0),
        )?;
        let after: Option<String> = conn
            .query_row(
                "SELECT v FROM metadata WHERE k=?",
                [SNAPSHOT_ORIGIN_GC_POSITION],
                |row| row.get(0),
            )
            .optional()?;
        let after = after.as_deref().unwrap_or(SNAPSHOT_IMPORT_ORIGIN_PREFIX);
        if observed
            || after != SNAPSHOT_IMPORT_ORIGIN_PREFIX
            || conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM metadata WHERE k>?1 AND k<?2)",
                params![after, SNAPSHOT_IMPORT_ORIGIN_UPPER_BOUND],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(true);
        }
    }
    for table in PROJECTION_STAGE_TABLES {
        if conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} t WHERE NOT EXISTS(SELECT 1 FROM projection_generations g WHERE g.generation=t.generation) OR EXISTS(SELECT 1 FROM projection_generations g WHERE g.generation=t.generation AND g.state IN ('promoted','failed','superseded')))"),
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(true);
        }
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projection_retained r JOIN projection_generations g ON g.generation=r.generation WHERE g.state IN ('failed','superseded')) OR EXISTS(SELECT 1 FROM projection_generations WHERE state='superseded')",
        [],
        |row| row.get(0),
    )?)
}

/// Bounded removal of stage rows no longer needed (promoted, failed or superseded) and of
/// retained sets that no longer govern suppression.
pub(crate) fn collect_garbage(conn: &Connection) -> Result<(), Error> {
    let metadata_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='metadata')",
        [],
        |row| row.get(0),
    )?;
    if metadata_exists {
        conn.execute(
            "DELETE FROM metadata WHERE rowid IN (SELECT m.rowid FROM metadata m WHERE m.k GLOB ? AND NOT EXISTS(SELECT 1 FROM snapshot_generations s WHERE s.generation=CAST(m.v AS INTEGER)) LIMIT ?)",
            params![format!("{SNAPSHOT_IMPORT_OBSERVED_PREFIX}*"), GC_BATCH],
        )?;
        collect_snapshot_origin_garbage(conn)?;
    }
    for table in PROJECTION_STAGE_TABLES {
        conn.execute(
            &format!("DELETE FROM {table} WHERE rowid IN (SELECT t.rowid FROM {table} t WHERE NOT EXISTS(SELECT 1 FROM projection_generations g WHERE g.generation=t.generation) OR EXISTS(SELECT 1 FROM projection_generations g WHERE g.generation=t.generation AND g.state IN ('promoted','failed','superseded')) LIMIT ?)"),
            params![GC_BATCH],
        )?;
    }
    conn.execute(
        "DELETE FROM projection_retained WHERE rowid IN (SELECT r.rowid FROM projection_retained r JOIN projection_generations g ON g.generation=r.generation WHERE g.state IN ('failed','superseded') LIMIT ?)",
        params![GC_BATCH],
    )?;
    conn.execute(
        "DELETE FROM projection_generations WHERE state='superseded' AND NOT EXISTS(SELECT 1 FROM projection_retained r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_books r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_deleted_books r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_contacts r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_deleted_members r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_notifications r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_tombstones r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_filters r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_pins r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_nicknames r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_folders r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_sender_blocklists r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_sender_unblock_requests r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_conversation_tones r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_notification_preferences r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_rcs_message_status r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_rcs_conversation_metadata r WHERE r.generation=projection_generations.generation)
           AND NOT EXISTS(SELECT 1 FROM projection_legacy_retained r WHERE r.generation=projection_generations.generation)",
        [],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_staged_removal_with_embedded_book_is_ignored() {
        let conn = Connection::open_in_memory().unwrap();
        crate::contacts::initialize(&conn).unwrap();
        initialize(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO deleted_contact_books VALUES('b1','owner',1,0);
             INSERT INTO device_successions VALUES('owner','successor','android','hint',1);",
        )
        .unwrap();
        let record = PrivatePayload::ContactRemoved {
            book_id: "b1".into(),
            contact_id: "c1".into(),
            tombstone: serde_json::json!({
                "contact_id":"c1","revision":"1","deleted_at":1,
                "book":{"id":"b1","owner_device_id":"owner","generation":"1"},
                "restored_contact":{"id":"c1","book_id":"b1","revision":"1","display_name":"Ada"}
            }),
        };
        assert!(stage(&conn, 1, "observer", "owner", 1, record).unwrap());
        for table in [
            "projection_books",
            "projection_contacts",
            "projection_covered_contacts",
        ] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{table}");
        }
    }

    #[test]
    fn staged_predecessor_contact_before_successor_book_is_not_retained() {
        let directory = tempfile::TempDir::new().unwrap();
        let device = crate::DeviceId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("stage-order.db"),
                vault_id: crate::VaultId::new(),
                device_id: device,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        conn.execute_batch(
            "INSERT INTO deleted_contact_books VALUES('b1','owner',1,0);
             INSERT INTO device_successions VALUES('owner','successor','android','hint',1);",
        )
        .unwrap();
        let predecessor = PrivatePayload::ContactUpserted {
            book: serde_json::json!({"id":"b1","owner_device_id":"owner","generation":"1"}),
            contact: serde_json::json!({"id":"c1","book_id":"b1","revision":"1","display_name":"Ada"}),
        };
        let successor = PrivatePayload::ContactBookState {
            book: serde_json::json!({"id":"b1","owner_device_id":"successor","generation":"1"}),
        };
        assert!(stage(conn, 1, "observer", "owner", 1, predecessor.clone()).unwrap());
        assert!(stage(conn, 1, "observer", "successor", 1, successor.clone()).unwrap());
        let books: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projection_books WHERE owner_device_id='successor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let contacts: i64 = conn
            .query_row("SELECT COUNT(*) FROM projection_contacts", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!((books, contacts), (1, 0));
        promote(conn, &ctx, 1, 0, &device.to_string()).unwrap();
        let books: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM contact_books WHERE id='b1' AND owner_device_id='successor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let contacts: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM contacts WHERE book_id='b1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((books, contacts), (1, 0));
        // Baseline without the block: first promotion has (b1, successor, c1); the second
        // promotion removes c1 because the stored successor no longer authorizes producer A.
        assert!(stage(conn, 2, "observer", "owner", 1, predecessor).unwrap());
        assert!(stage(conn, 2, "observer", "successor", 1, successor).unwrap());
        promote(conn, &ctx, 2, 0, &device.to_string()).unwrap();
        let books: Vec<(String, String)> = conn
            .prepare("SELECT id,owner_device_id FROM contact_books ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let contacts: Vec<String> = conn
            .prepare("SELECT id FROM contacts ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(books, [("b1".to_owned(), "successor".to_owned())]);
        assert!(contacts.is_empty());
    }

    #[test]
    fn middle_fence_blocks_ancestor_contact_before_terminal_successor_book() {
        let directory = tempfile::TempDir::new().unwrap();
        let device = crate::DeviceId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("middle-fence-stage.db"),
                vault_id: crate::VaultId::new(),
                device_id: device,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        // SQL-seeded lineage/fence: an ancestor contact before C's book illustrates the
        // stage-order limit. The base promotes it in import one and removes it in import two.
        conn.execute_batch(
            "INSERT INTO device_successions VALUES('a','b','android','hint',1),('b','c','android','hint',1);
             INSERT INTO deleted_contact_books VALUES('b1','b',1,0);",
        )
        .unwrap();
        let original = PrivatePayload::ContactUpserted {
            book: serde_json::json!({"id":"b1","owner_device_id":"a","generation":"1"}),
            contact: serde_json::json!({"id":"adopted","book_id":"b1","revision":"1","display_name":"Ada"}),
        };
        let continued = PrivatePayload::ContactBookState {
            book: serde_json::json!({"id":"b1","owner_device_id":"c","generation":"1"}),
        };
        for generation in [1, 2] {
            assert!(stage(conn, generation, "observer", "a", 1, original.clone()).unwrap());
            assert!(stage(conn, generation, "observer", "c", 1, continued.clone()).unwrap());
            promote(conn, &ctx, generation, 0, &device.to_string()).unwrap();
            let books: Vec<(String, String)> = conn
                .prepare("SELECT id,owner_device_id FROM contact_books ORDER BY id")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let contacts: i64 = conn
                .query_row("SELECT COUNT(*) FROM contacts", [], |row| row.get(0))
                .unwrap();
            assert_eq!(books, [("b1".to_owned(), "c".to_owned())]);
            assert_eq!(contacts, 0, "import {generation}");
        }
    }

    #[test]
    fn previously_staged_book_survives_fence_and_succession_before_promotion() {
        let directory = tempfile::TempDir::new().unwrap();
        let device = crate::DeviceId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("stage-race.db"),
                vault_id: crate::VaultId::new(),
                device_id: device,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        let upsert = PrivatePayload::ContactUpserted {
            book: serde_json::json!({"id":"b1","owner_device_id":"owner","generation":"1"}),
            contact: serde_json::json!({"id":"c1","book_id":"b1","revision":"1","display_name":"Ada"}),
        };
        assert!(stage(conn, 1, "observer", "owner", 1, upsert).unwrap());
        conn.execute_batch(
            "INSERT INTO deleted_contact_books VALUES('b1','owner',1,0);
             INSERT INTO device_successions VALUES('owner','successor','android','hint',1);",
        )
        .unwrap();
        promote(conn, &ctx, 1, 0, &device.to_string()).unwrap();
        let owner: String = conn
            .query_row(
                "SELECT owner_device_id FROM contact_books WHERE id='b1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let contacts: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM contacts WHERE book_id='b1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((owner.as_str(), contacts), ("successor", 1));
    }

    #[test]
    fn invalid_fenced_predecessor_stage_base_outcomes() {
        for (case, book, contact, expected, books) in [
            (
                "foreign owner",
                serde_json::json!({"id":"b1","owner_device_id":"foreign","generation":"1"}),
                serde_json::json!({"id":"c1","book_id":"b1","revision":"1","display_name":"Ada"}),
                true,
                0,
            ),
            (
                "malformed state revision",
                serde_json::json!({"id":"b1","owner_device_id":"owner","generation":"1","state_revision":"07"}),
                serde_json::json!({"id":"c1","book_id":"b1","revision":"1","display_name":"Ada"}),
                false,
                0,
            ),
            (
                "malformed contact",
                serde_json::json!({"id":"b1","owner_device_id":"owner","generation":"1"}),
                serde_json::json!({"id":"c1","book_id":"b1","revision":"07","display_name":"Ada"}),
                false,
                0,
            ),
        ] {
            let conn = Connection::open_in_memory().unwrap();
            crate::contacts::initialize(&conn).unwrap();
            initialize(&conn).unwrap();
            conn.execute_batch(
                "CREATE TABLE metadata(k TEXT PRIMARY KEY,v TEXT NOT NULL);
                 INSERT INTO deleted_contact_books VALUES('b1','owner',1,0);
                 INSERT INTO device_successions VALUES('owner','successor','android','hint',1);
                 INSERT INTO projection_generations(generation,high_water,state) VALUES(1,0,'staging');",
            )
            .unwrap();
            let applied = stage(
                &conn,
                1,
                "observer",
                "owner",
                1,
                PrivatePayload::ContactUpserted { book, contact },
            )
            .unwrap();
            assert_eq!(applied, expected, "{case}");
            if !applied {
                fail(&conn, 1, "invalid_payload").unwrap();
            }
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM projection_books", [], |row| {
                    row.get(0)
                })
                .unwrap();
            // The base left a book row for the malformed contact. That projection fails;
            // advance selects only draining or staging generations, never failed ones.
            assert_eq!(count, books, "{case}");
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM projection_contacts", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{case}");
        }
    }

    #[test]
    fn in_flight_stage_with_legacy_staged_contact_restarts_on_upgrade() {
        let conn = Connection::open_in_memory().unwrap();
        crate::contacts::initialize(&conn).unwrap();
        initialize(&conn).unwrap();
        conn.execute_batch("CREATE TABLE IF NOT EXISTS metadata(k TEXT PRIMARY KEY, v TEXT);")
            .unwrap();
        // Stage 1 staged a contact before provenance existed: its generation is unknown.
        // Stage 2 staged the same kind of contact with provenance and must be left alone.
        conn.execute_batch(
            "INSERT INTO projection_generations(generation,high_water,state) VALUES(1,0,'staging'),(2,0,'staging');
             INSERT INTO projection_contacts(generation,book_id,contact_id,revision,body,deleted_at,publication_owner,publication_generation) VALUES(1,'b1','c1',1,'{}',NULL,'owner',NULL),(2,'b1','c1',1,'{}',NULL,'owner',1);",
        )
        .unwrap();

        initialize(&conn).unwrap();

        let stage = |generation: i64| -> (String, Option<String>) {
            conn.query_row(
                "SELECT state,reason FROM projection_generations WHERE generation=?",
                [generation],
                |row| Ok((row.get(0).unwrap(), row.get(1).unwrap())),
            )
            .unwrap()
        };
        assert_eq!(
            stage(1),
            ("failed".into(), Some(LEGACY_PROVENANCE_MISSING.into()))
        );
        assert_eq!(stage(2), ("staging".into(), None));
        let latch: String = conn
            .query_row("SELECT v FROM metadata WHERE k=?", [REPAIR_LATCH], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(latch, "upgrade");
        let owner: String = conn
            .query_row(
                "SELECT publication_owner FROM projection_contacts WHERE generation=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            owner, "owner",
            "the legacy owner is backfilled, not invented"
        );
    }

    #[test]
    fn promotion_keeps_register_ids_when_merge_follows_staging() {
        let directory = tempfile::TempDir::new().unwrap();
        let device = crate::DeviceId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("stage-merge.db"),
                vault_id: crate::VaultId::new(),
                device_id: device,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let source = crate::ConversationId::new();
        let target = crate::ConversationId::new();
        let producer = crate::DeviceId::new().to_string();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        for payload in [
            PrivatePayload::ConversationPin {
                conversation_id: source,
                pinned: true,
                logical_revision: 1,
                writer_device_id: producer.clone(),
            },
            PrivatePayload::ConversationFolder {
                conversation_id: source,
                folder: crate::ConversationFolder::Spam,
                archived_through_ms: None,
                logical_revision: 1,
                writer_device_id: producer.clone(),
            },
        ] {
            assert!(reduce(conn, 1, &device.to_string(), &producer, 1, payload).unwrap());
        }
        conn.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            params![source.to_string(), target.to_string()],
        )
        .unwrap();
        promote(conn, &ctx, 1, 0, &device.to_string()).unwrap();
        for table in ["conversation_pins", "conversation_folders"] {
            let id: String = conn
                .query_row(&format!("SELECT conversation_id FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(id, source.to_string());
        }
    }

    #[test]
    fn staged_nicknames_promote_winners_tombstones_and_keep_local_outbox() {
        let directory = tempfile::TempDir::new().unwrap();
        let device = crate::DeviceId::new();
        let vault_id = crate::VaultId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("stage-nicknames.db"),
                vault_id,
                device_id: device,
            },
            crate::DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let me = device.to_string();
        let local = client
            .capture_incoming(crate::IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "local".into(),
                provider_message_id: Some("nickname-local".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        client
            .set_conversation_nickname(local, Some("Local".into()))
            .unwrap();
        let winner = crate::ConversationId::new();
        let cleared = crate::ConversationId::new();
        let stale = crate::ConversationId::new();
        let producer = crate::DeviceId::new().to_string();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        conn.execute(
            "INSERT INTO conversation_nicknames(conversation_id,nickname,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(?,?,1,?,?,1)",
            params![stale.to_string(), "Stale", producer, producer],
        )
        .unwrap();
        for (sequence, payload) in [
            (
                1,
                PrivatePayload::ConversationNickname {
                    conversation_id: winner,
                    nickname: Some("Alpha".into()),
                    logical_revision: 2,
                    writer_device_id: producer.clone(),
                },
            ),
            (
                2,
                PrivatePayload::ConversationNickname {
                    conversation_id: winner,
                    nickname: Some("Older".into()),
                    logical_revision: 1,
                    writer_device_id: producer.clone(),
                },
            ),
            (
                3,
                PrivatePayload::ConversationNickname {
                    conversation_id: cleared,
                    nickname: None,
                    logical_revision: 3,
                    writer_device_id: producer.clone(),
                },
            ),
        ] {
            assert!(reduce(conn, 1, &me, &producer, sequence, payload).unwrap());
        }
        promote(conn, &ctx, 1, 0, &me).unwrap();

        let nickname = |id: crate::ConversationId| -> Option<(Option<String>, i64)> {
            conn.query_row(
                "SELECT nickname,logical_revision FROM conversation_nicknames WHERE conversation_id=?",
                [id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .unwrap()
        };
        assert_eq!(nickname(winner), Some((Some("Alpha".into()), 2)));
        assert_eq!(nickname(cleared), Some((None, 3)));
        assert_eq!(nickname(stale), None);
        assert_eq!(
            nickname(local).map(|(name, _)| name),
            Some(Some("Local".into())),
            "an unuploaded local nickname is kept"
        );
    }

    #[test]
    fn promotion_keeps_unuploaded_local_clear_tombstone_over_older_staged_name() {
        let directory = tempfile::TempDir::new().unwrap();
        let device = crate::DeviceId::new();
        let vault_id = crate::VaultId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("tombstone-promotion.db"),
                vault_id,
                device_id: device,
            },
            crate::DatabaseKey::new(&[10; 32]).unwrap(),
        )
        .unwrap();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let me = device.to_string();
        let local = client
            .capture_incoming(crate::IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "local".into(),
                provider_message_id: Some("tombstone-local".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        client
            .set_conversation_nickname(local, Some("Local".into()))
            .unwrap();
        // The clear is a local write that no upload has confirmed yet.
        client.set_conversation_nickname(local, None).unwrap();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        let tombstone: (Option<String>, i64) = conn
            .query_row(
                "SELECT nickname,logical_revision FROM conversation_nicknames WHERE conversation_id=?",
                [local.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(tombstone.0, None);

        let producer = crate::DeviceId::new().to_string();
        assert!(
            reduce(
                conn,
                1,
                &me,
                &producer,
                1,
                PrivatePayload::ConversationNickname {
                    conversation_id: local,
                    nickname: Some("Older staged".into()),
                    logical_revision: 1,
                    writer_device_id: producer.clone(),
                },
            )
            .unwrap()
        );
        promote(conn, &ctx, 1, 0, &me).unwrap();

        let after: (Option<String>, i64) = conn
            .query_row(
                "SELECT nickname,logical_revision FROM conversation_nicknames WHERE conversation_id=?",
                [local.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            after, tombstone,
            "an older staged name never replaces the unuploaded local clear"
        );
    }

    #[test]
    fn staged_pin_and_folder_keep_original_conversation() {
        let conn = Connection::open_in_memory().unwrap();
        initialize(&conn).unwrap();
        conn.execute_batch("CREATE TABLE conversation_merges(source_id TEXT PRIMARY KEY, target_id TEXT NOT NULL);").unwrap();
        let source = crate::ConversationId::new();
        let target = crate::ConversationId::new();
        let writer = crate::DeviceId::new().to_string();
        conn.execute(
            "INSERT INTO conversation_merges VALUES(?,?)",
            params![source.to_string(), target.to_string()],
        )
        .unwrap();
        for payload in [
            PrivatePayload::ConversationPin {
                conversation_id: source,
                pinned: true,
                logical_revision: 1,
                writer_device_id: writer.clone(),
            },
            PrivatePayload::ConversationFolder {
                conversation_id: source,
                folder: crate::ConversationFolder::Spam,
                archived_through_ms: None,
                logical_revision: 1,
                writer_device_id: writer.clone(),
            },
        ] {
            assert!(reduce(&conn, 1, "other", &writer, 1, payload).unwrap());
        }
        for table in [
            "projection_conversation_pins",
            "projection_conversation_folders",
        ] {
            let id: String = conn
                .query_row(&format!("SELECT conversation_id FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(id, source.to_string());
        }
    }

    #[test]
    fn staged_rcs_status_merges_rank_and_reported_evidence_independently() {
        let conn = Connection::open_in_memory().unwrap();
        initialize(&conn).unwrap();
        let message_id = crate::MessageId::new();

        for (status, rcs_reported) in [
            (crate::RcsMessageStatus::Sent, true),
            (crate::RcsMessageStatus::Read, false),
        ] {
            assert!(
                reduce(
                    &conn,
                    1,
                    "device",
                    "device",
                    1,
                    PrivatePayload::RcsMessageStatus {
                        message_id,
                        status,
                        rcs_reported,
                    },
                )
                .unwrap()
            );
        }

        assert_eq!(
            conn.query_row(
                "SELECT status_rank,rcs_reported FROM projection_rcs_message_status WHERE generation=1 AND message_id=?",
                [message_id.to_string()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
            )
            .unwrap(),
            (5, true)
        );
    }

    #[test]
    fn staged_rcs_metadata_keeps_the_monotonic_revision_writer_tuple() {
        let conn = Connection::open_in_memory().unwrap();
        initialize(&conn).unwrap();
        conn.execute_batch("CREATE TABLE conversation_merges(source_id TEXT PRIMARY KEY, target_id TEXT NOT NULL);").unwrap();
        let conversation_id = crate::ConversationId::new();
        conn.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            params![
                conversation_id.to_string(),
                crate::ConversationId::new().to_string()
            ],
        )
        .unwrap();
        let producer = crate::DeviceId::new();
        for (revision, encrypted) in [(2, true), (1, false)] {
            assert!(
                reduce(
                    &conn,
                    1,
                    "device",
                    &producer.to_string(),
                    1,
                    PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
                        conversation_id,
                        transport: crate::RcsConversationTransport::Rcs,
                        rcs_encryption: Some(encrypted),
                        rcs_history_gap: false,
                        logical_revision: revision,
                        writer_device_id: producer.to_string(),
                    }),
                )
                .unwrap()
            );
        }
        assert_eq!(
            conn.query_row(
                "SELECT logical_revision,writer_device_id,rcs_encryption FROM projection_rcs_conversation_metadata WHERE generation=1 AND conversation_id=?",
                [conversation_id.to_string()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)),
            )
            .unwrap(),
            (2, producer.to_string(), true)
        );
    }

    fn latch(conn: &Connection) -> Option<String> {
        conn.query_row("SELECT v FROM metadata WHERE k=?", [REPAIR_LATCH], |r| {
            r.get(0)
        })
        .optional()
        .unwrap()
    }

    #[test]
    fn upgrade_latches_one_repair_and_fresh_databases_do_not() {
        // Existing database (metadata present, projection tables absent): latched once.
        let upgraded = Connection::open_in_memory().unwrap();
        upgraded
            .execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);")
            .unwrap();
        initialize(&upgraded).unwrap();
        assert_eq!(latch(&upgraded).as_deref(), Some("upgrade"));
        upgraded
            .execute("DELETE FROM metadata WHERE k=?", [REPAIR_LATCH])
            .unwrap();
        // Later opens never re-latch.
        initialize(&upgraded).unwrap();
        assert_eq!(latch(&upgraded), None);

        // Fresh database: initialize runs before the core schema exists.
        let fresh = Connection::open_in_memory().unwrap();
        initialize(&fresh).unwrap();
        fresh
            .execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);")
            .unwrap();
        initialize(&fresh).unwrap();
        assert_eq!(latch(&fresh), None);
    }

    fn states(conn: &Connection) -> Vec<(i64, String, Option<String>)> {
        conn.prepare(
            "SELECT generation,state,reason FROM projection_generations ORDER BY generation",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    #[test]
    fn provenance_upgrade_fails_in_flight_generations_and_keeps_visible_rows() {
        // A database whose projection schema predates legacy provenance, with a promoted, a
        // staging and a draining generation and some visible state.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE notifications(notification_key TEXT PRIMARY KEY);
             INSERT INTO notifications VALUES('n1');
             CREATE TABLE projection_generations(generation INTEGER PRIMARY KEY, high_water INTEGER NOT NULL,
               state TEXT NOT NULL CHECK(state IN ('draining','staging','promoted','failed','superseded')),
               progress INTEGER NOT NULL DEFAULT 0, reason TEXT);
             CREATE TABLE projection_retained(generation INTEGER NOT NULL, cursor INTEGER NOT NULL, PRIMARY KEY(generation,cursor));
             INSERT INTO projection_generations(generation,high_water,state) VALUES(1,5,'promoted'),(2,8,'staging'),(3,9,'draining');
             INSERT INTO projection_retained VALUES(1,4),(2,7);",
        )
        .unwrap();
        initialize(&conn).unwrap();
        let reason = Some(LEGACY_PROVENANCE_MISSING.to_owned());
        assert_eq!(
            states(&conn),
            [
                (1, "promoted".into(), None),
                (2, "failed".into(), reason.clone()),
                (3, "failed".into(), reason.clone()),
            ]
        );
        assert_eq!(latch(&conn).as_deref(), Some("upgrade"));
        let visible: i64 = conn
            .query_row("SELECT COUNT(*) FROM notifications", [], |r| r.get(0))
            .unwrap();
        assert_eq!(visible, 1, "visible state is untouched");
        assert!(!is_draining(&conn, 3).unwrap());
        drained(&conn, 3).unwrap();
        assert_eq!(states(&conn)[2], (3, "failed".into(), reason));
    }

    #[test]
    fn provenance_upgrade_without_in_flight_generation_does_not_latch() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE projection_generations(generation INTEGER PRIMARY KEY, high_water INTEGER NOT NULL,
               state TEXT NOT NULL CHECK(state IN ('draining','staging','promoted','failed','superseded')),
               progress INTEGER NOT NULL DEFAULT 0, reason TEXT);
             INSERT INTO projection_generations(generation,high_water,state) VALUES(1,5,'promoted');",
        )
        .unwrap();
        initialize(&conn).unwrap();
        assert_eq!(states(&conn), [(1, "promoted".into(), None)]);
        assert_eq!(latch(&conn), None);
    }

    #[test]
    fn garbage_collection_reclaims_orphan_failed_and_superseded_rcs_rows_in_batches() {
        let conn = Connection::open_in_memory().unwrap();
        initialize(&conn).unwrap();
        conn.execute(
            "INSERT INTO projection_generations(generation,high_water,state) VALUES(1,1,'superseded'),(2,2,'failed'),(3,3,'staging')",
            [],
        )
        .unwrap();
        conn.execute_batch(&format!(
            "WITH RECURSIVE rows(value) AS (VALUES(1) UNION ALL SELECT value+1 FROM rows WHERE value<{})
             INSERT INTO projection_rcs_message_status(generation,message_id,status_rank,rcs_reported)
             SELECT 1,printf('message-%d',value),0,0 FROM rows;
             WITH RECURSIVE rows(value) AS (VALUES(1) UNION ALL SELECT value+1 FROM rows WHERE value<{})
             INSERT INTO projection_rcs_conversation_metadata(generation,conversation_id,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence)
              SELECT 1,printf('conversation-%d',value),NULL,0,value,'writer','producer',value FROM rows;
             WITH RECURSIVE rows(value) AS (VALUES(1) UNION ALL SELECT value+1 FROM rows WHERE value<{})
             INSERT INTO projection_rcs_message_status(generation,message_id,status_rank,rcs_reported)
             SELECT 4,printf('orphan-message-%d',value),0,0 FROM rows;
             WITH RECURSIVE rows(value) AS (VALUES(1) UNION ALL SELECT value+1 FROM rows WHERE value<{})
             INSERT INTO projection_rcs_conversation_metadata(generation,conversation_id,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence)
             SELECT 5,printf('orphan-conversation-%d',value),NULL,0,value,'writer','producer',value FROM rows;
              INSERT INTO projection_rcs_message_status(generation,message_id,status_rank,rcs_reported) VALUES(2,'failed-message',0,0),(3,'active-message',0,0);
              INSERT INTO projection_rcs_conversation_metadata(generation,conversation_id,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(2,'failed-conversation',NULL,0,1,'writer','producer',1),(3,'active-conversation',NULL,0,1,'writer','producer',1);",
            GC_BATCH + 1,
            GC_BATCH + 1,
            GC_BATCH + 1,
            GC_BATCH + 1
        ))
        .unwrap();

        collect_garbage(&conn).unwrap();
        for table in [
            "projection_rcs_message_status",
            "projection_rcs_conversation_metadata",
        ] {
            let remaining: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE generation != 3"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                remaining,
                GC_BATCH + 3,
                "{table} must delete only one bounded batch"
            );
        }
        assert_eq!(
            states(&conn),
            [
                (1, "superseded".into(), None),
                (2, "failed".into(), None),
                (3, "staging".into(), None),
            ],
            "superseded parent must remain while both RCS child tables are partially drained"
        );
        for table in [
            "projection_rcs_message_status",
            "projection_rcs_conversation_metadata",
        ] {
            let children: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE generation=1"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(children, 1, "{table} must still hold a superseded child");
        }
        collect_garbage(&conn).unwrap();
        for table in [
            "projection_rcs_message_status",
            "projection_rcs_conversation_metadata",
        ] {
            let remaining: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE generation != 3"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 3, "{table} must require more than one batch");
            let superseded: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE generation=1"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(superseded, 0, "{table} superseded children are now empty");
        }
        assert_eq!(
            states(&conn),
            [(2, "failed".into(), None), (3, "staging".into(), None)],
            "superseded parent is reclaimed only after both RCS child tables empty"
        );
        collect_garbage(&conn).unwrap();
        for table in [
            "projection_rcs_message_status",
            "projection_rcs_conversation_metadata",
        ] {
            let remaining: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE generation != 3"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0, "{table} must fully collect stale rows");
        }
        assert_eq!(
            states(&conn),
            [(2, "failed".into(), None), (3, "staging".into(), None)]
        );
        for table in [
            "projection_rcs_message_status",
            "projection_rcs_conversation_metadata",
        ] {
            let active: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE generation=3"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(active, 1, "active staging row in {table} must remain");
        }
    }

    #[test]
    fn semantic_invalid_rcs_metadata_is_not_snapshot_isolation_eligible() {
        use peppy_crypto::{
            KeyPurpose, create_vault_check_header, derive_purpose_key, derive_root_key, encrypt,
        };

        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = crate::VaultId::new();
        let producer = crate::DeviceId::new();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("semantic-invalid.db"),
                vault_id,
                device_id: producer,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let metadata = crate::RcsConversationMetadata {
            conversation_id: crate::ConversationId::new(),
            transport: crate::RcsConversationTransport::Rcs,
            rcs_encryption: Some(true),
            rcs_history_gap: false,
            logical_revision: 0,
            writer_device_id: producer.to_string(),
        };
        let mut envelope = crate::Envelope {
            owner_only: false,
            protocol_version: 1,
            envelope_id: crate::EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: producer,
            producer_sequence: crate::SourceSequence(1),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        let plain = serde_json::to_vec(&PrivatePayload::RcsConversationMetadata(metadata)).unwrap();
        let key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let encrypted = encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
        envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
        let wire = serde_json::to_vec(&envelope).unwrap();
        let mut store = client.lock().unwrap();
        let (_, ctx) = store.parts();
        assert!(!authenticated_rcs_event(&ctx, &wire));
    }

    #[test]
    fn legacy_staged_metadata_is_recovered_before_promotion() {
        use peppy_crypto::{
            KeyPurpose, create_vault_check_header, derive_purpose_key, derive_root_key, encrypt,
        };
        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = crate::VaultId::new();
        let producer = crate::DeviceId::new();
        let source = crate::ConversationId::new();
        let second_source = crate::ConversationId::new();
        let survivor = crate::ConversationId::new();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("legacy.db"),
                vault_id,
                device_id: producer,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let compaction = crate::CompactionMetadata {
            key: vec![1; 32],
            terminal: false,
            supersedes: vec![],
            checkpoint: false,
        };
        let payload = PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
            conversation_id: source,
            transport: crate::RcsConversationTransport::Rcs,
            rcs_encryption: Some(true),
            rcs_history_gap: false,
            logical_revision: 1,
            writer_device_id: producer.to_string(),
        });
        let mut envelope = crate::Envelope {
            owner_only: false,
            protocol_version: 1,
            envelope_id: crate::EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: producer,
            producer_sequence: crate::SourceSequence(1),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: Some(compaction.clone()),
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        let plain = crate::serialize_authenticated_payload(&payload, Some(&compaction)).unwrap();
        let key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let encrypted = encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
        envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
        let first_wire = serde_json::to_vec(&envelope).unwrap();
        envelope.envelope_id = crate::EnvelopeId::new();
        envelope.producer_sequence = crate::SourceSequence(2);
        let second_payload =
            PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
                conversation_id: second_source,
                transport: crate::RcsConversationTransport::Rcs,
                rcs_encryption: Some(false),
                rcs_history_gap: true,
                logical_revision: 1,
                writer_device_id: producer.to_string(),
            });
        let plain =
            crate::serialize_authenticated_payload(&second_payload, Some(&compaction)).unwrap();
        let encrypted = encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
        envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        crate::set_meta(conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
        conn.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            params![source.to_string(), survivor.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO journal(cursor,wire,status) VALUES(1,?,'pending')",
            [first_wire],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO journal(cursor,wire,status) VALUES(2,?,'pending')",
            [serde_json::to_vec(&envelope).unwrap()],
        )
        .unwrap();
        conn.execute("INSERT INTO projection_generations(generation,high_water,state,progress,remaining) VALUES(1,2,'staging',2,0)", []).unwrap();
        conn.execute(
            "INSERT INTO projection_retained(generation,cursor) VALUES(1,1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_retained(generation,cursor) VALUES(1,2)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO projection_rcs_conversation_metadata(generation,conversation_id,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(1,?,1,0,1,?,?,1)", params![survivor.to_string(), producer.to_string(), producer.to_string()]).unwrap();
        let empty_keys = std::collections::BTreeMap::new();
        let locked = Ctx {
            vault_id,
            device_id: producer,
            keys: &empty_keys,
            active_epoch: None,
        };
        assert_eq!(
            advance(conn, &locked, 10, &mut crate::ApplyReport::default()).unwrap(),
            Some(2)
        );
        assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM projection_rcs_conversation_metadata WHERE generation=1 AND exact_conversation_id=0)", [], |r| r.get::<_, bool>(0)).unwrap());
        let mut report = crate::ApplyReport::default();
        assert_eq!(advance(conn, &ctx, 1, &mut report).unwrap(), Some(2));
        assert_eq!(report.drained, 1);
        assert_eq!(report.snapshot_remaining, 1);
        assert_eq!(
            crate::get_meta(conn, &restage_key(1)).unwrap().as_deref(),
            Some("1:1")
        );
        let mut zero_report = crate::ApplyReport::default();
        assert_eq!(advance(conn, &ctx, 0, &mut zero_report).unwrap(), Some(2));
        assert_eq!(zero_report.drained, 0);
        assert_eq!(zero_report.snapshot_remaining, 1);
        assert_eq!(
            crate::get_meta(conn, &restage_key(1)).unwrap().as_deref(),
            Some("1:1")
        );
        assert_eq!(
            advance(conn, &ctx, 1, &mut crate::ApplyReport::default()).unwrap(),
            None
        );
        assert_eq!(crate::get_meta(conn, &restage_key(1)).unwrap(), None);
        let promoted: std::collections::BTreeSet<String> = conn
            .prepare("SELECT conversation_id FROM rcs_conversation_metadata")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            promoted,
            [source.to_string(), second_source.to_string()]
                .into_iter()
                .collect()
        );
        let identity = format!("rcs-conversation-metadata:{source}");
        assert!(
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM compaction_frontier WHERE identity=?)",
                [identity],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        assert_eq!(
            crate::get_meta(conn, "conversation_merge_dirty")
                .unwrap()
                .as_deref(),
            Some("1")
        );
        crate::conversation_merge::converge(conn, 100).unwrap();
        assert!(
            !conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?)",
                    [source.to_string()],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap()
        );
    }

    #[test]
    fn legacy_restage_missing_epoch_fails_without_blocking_live_apply() {
        use peppy_crypto::{
            KeyPurpose, create_vault_check_header, derive_purpose_key, derive_root_key, encrypt,
        };
        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = crate::VaultId::new();
        let producer = crate::DeviceId::new();
        let source = crate::ConversationId::new();
        let live = crate::ConversationId::new();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("partial-unlock.db"),
                vault_id,
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let profile1 = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let profile2 = peppy_crypto::KeyProfile::new(vault_id.0, 2).unwrap();
        let root1 = derive_root_key("correct horse battery staple", &profile1).unwrap();
        let root2 = derive_root_key("correct horse battery staple", &profile2).unwrap();
        let header2 = create_vault_check_header(&root2, profile2.clone()).unwrap();
        client
            .unlock(&profile2, &header2, "correct horse battery staple")
            .unwrap();
        let make_envelope = |profile: &peppy_crypto::KeyProfile, root: &_, sequence, payload| {
            let mut envelope = crate::Envelope {
                owner_only: false,
                protocol_version: 1,
                envelope_id: crate::EnvelopeId::new(),
                command_id: None,
                vault_id,
                producer_device_id: producer,
                producer_sequence: crate::SourceSequence(sequence),
                key_epoch: profile.key_epoch,
                crypto_suite: profile.crypto_suite,
                profile_fingerprint: profile.fingerprint().unwrap(),
                purpose: EnvelopePurpose::Event,
                route: None,
                compaction: None,
                origin_tag: None,
                ciphertext: Vec::new(),
            };
            let plain = crate::serialize_authenticated_payload(&payload, None).unwrap();
            let key = derive_purpose_key(root, profile, KeyPurpose::Event).unwrap();
            let encrypted = encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
            envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
            envelope
        };
        let retained = make_envelope(
            &profile1,
            &root1,
            1,
            PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
                conversation_id: source,
                transport: crate::RcsConversationTransport::Rcs,
                rcs_encryption: Some(true),
                rcs_history_gap: false,
                logical_revision: 1,
                writer_device_id: producer.to_string(),
            }),
        );
        let live_record = make_envelope(
            &profile2,
            &root2,
            2,
            PrivatePayload::ConversationNickname {
                conversation_id: live,
                nickname: Some("live".into()),
                logical_revision: 1,
                writer_device_id: producer.to_string(),
            },
        );
        client.ingest(&retained, crate::Cursor(1)).unwrap();
        client.ingest(&live_record, crate::Cursor(2)).unwrap();
        {
            let store = client.lock().unwrap();
            assert!(!store.keys.contains_key(&1));
            assert!(store.keys.contains_key(&2));
            let conn = &store.conn;
            conn.execute("INSERT INTO projection_generations(generation,high_water,state,progress,remaining) VALUES(1,1,'staging',1,0)", []).unwrap();
            conn.execute(
                "INSERT INTO projection_retained(generation,cursor) VALUES(1,1)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO projection_rcs_conversation_metadata(generation,conversation_id,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(1,?,1,0,1,?,?,1)", params![source.to_string(), producer.to_string(), producer.to_string()]).unwrap();
        }
        let report = client.apply_pending(10).unwrap();
        assert_eq!(report.applied, 1);
        let store = client.lock().unwrap();
        let conn = &store.conn;
        let state: (String, Option<String>) = conn
            .query_row(
                "SELECT state,reason FROM projection_generations WHERE generation=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, ("failed".into(), Some("keys_unavailable".into())));
        assert_eq!(crate::get_meta(conn, &restage_key(1)).unwrap(), None);
        let status: String = conn
            .query_row("SELECT status FROM journal WHERE cursor=2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "applied");
        let nickname: String = conn
            .query_row(
                "SELECT nickname FROM conversation_nicknames WHERE conversation_id=?",
                [live.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(nickname, "live");
    }

    #[test]
    fn omitted_metadata_is_superseded_and_advances_processed_frontier() {
        use peppy_crypto::{
            KeyPurpose, create_vault_check_header, derive_purpose_key, derive_root_key, encrypt,
        };
        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = crate::VaultId::new();
        let producer = crate::DeviceId::new();
        let conversation_id = crate::ConversationId::new();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("supersede.db"),
                vault_id,
                device_id: producer,
            },
            crate::DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let compaction = crate::CompactionMetadata {
            key: vec![1; 32],
            terminal: false,
            supersedes: vec![],
            checkpoint: false,
        };
        let payload = PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
            conversation_id,
            transport: crate::RcsConversationTransport::Rcs,
            rcs_encryption: Some(true),
            rcs_history_gap: false,
            logical_revision: 1,
            writer_device_id: producer.to_string(),
        });
        let mut envelope = crate::Envelope {
            owner_only: false,
            protocol_version: 1,
            envelope_id: crate::EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: producer,
            producer_sequence: crate::SourceSequence(1),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: Some(compaction.clone()),
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        let plain = crate::serialize_authenticated_payload(&payload, Some(&compaction)).unwrap();
        let key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let encrypted = encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
        envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        // A generation already draining at upgrade has an unknown retained count.
        conn.execute(
            "INSERT INTO projection_generations(generation,high_water,state,remaining) VALUES(99,3,'draining',NULL)",
            [],
        )
        .unwrap();
        let wire = serde_json::to_vec(&envelope).unwrap();
        for cursor in 1..=3 {
            conn.execute(
                "INSERT INTO journal(cursor,wire,status) VALUES(?,?,'pending')",
                params![cursor, &wire],
            )
            .unwrap();
            if cursor < 3 {
                conn.execute(
                    "INSERT INTO projection_retained(generation,cursor) VALUES(99,?)",
                    [cursor],
                )
                .unwrap();
            }
        }
        retain(conn, 99, 3, &wire).unwrap();
        drained(conn, 99).unwrap();
        for expected_remaining in [2, 1, 0] {
            let mut report = crate::ApplyReport::default();
            advance(conn, &ctx, 1, &mut report).unwrap();
            assert_eq!(report.drained, 1);
            assert_eq!(report.snapshot_remaining, expected_remaining);
        }
        assert_eq!(
            conn.query_row(
                "SELECT state FROM projection_generations WHERE generation=99",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "promoted"
        );
        conn.execute_batch("DELETE FROM projection_retained WHERE generation=99; DELETE FROM projection_generations WHERE generation=99; DELETE FROM journal WHERE cursor<=3;").unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 10).unwrap(), 0);
        conn.execute(
            "INSERT INTO projection_generations(generation,high_water,state) VALUES(1,2,'failed')",
            [],
        )
        .unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 10).unwrap(), 0);
        conn.execute("DELETE FROM projection_generations WHERE generation=1", [])
            .unwrap();
        conn.execute("INSERT INTO journal(cursor,wire,status,reason) VALUES(1,?,'pending','snapshot_rcs_isolated')", [serde_json::to_vec(&envelope).unwrap()]).unwrap();
        conn.execute(
            "INSERT INTO metadata(k,v) VALUES('snapshot_import_origin:1','1')",
            [],
        )
        .unwrap();
        let mut newer = envelope.clone();
        newer.envelope_id = crate::EnvelopeId::new();
        newer.producer_sequence = crate::SourceSequence(2);
        let newer_payload =
            PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
                conversation_id,
                transport: crate::RcsConversationTransport::Rcs,
                rcs_encryption: Some(false),
                rcs_history_gap: false,
                logical_revision: 2,
                writer_device_id: producer.to_string(),
            });
        let plain =
            crate::serialize_authenticated_payload(&newer_payload, Some(&compaction)).unwrap();
        let encrypted = encrypt(&key, &newer.aad_bytes().unwrap(), &plain).unwrap();
        newer.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
        conn.execute("INSERT INTO journal(cursor,wire,status,reason) VALUES(30,?,'pending','snapshot_rcs_isolated')", [serde_json::to_vec(&newer).unwrap()]).unwrap();
        conn.execute("INSERT INTO projection_generations(generation,high_water,state) VALUES(1,30,'staging')", []).unwrap();
        conn.execute(
            "INSERT INTO projection_retained(generation,cursor) VALUES(1,30)",
            [],
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        advance(&tx, &ctx, 10, &mut crate::ApplyReport::default()).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT state FROM projection_generations WHERE generation=1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "promoted"
        );
        assert_eq!(
            conn.query_row(
                "SELECT logical_revision FROM rcs_conversation_metadata WHERE conversation_id=?",
                [conversation_id.to_string()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        crate::set_meta(conn, "receive_cursor", "1").unwrap();
        crate::set_meta(conn, "processed_cursor", "0").unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 10).unwrap(), 1);
        assert_eq!(
            conn.query_row(
                "SELECT status,reason FROM journal WHERE cursor=1",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            )
            .unwrap(),
            ("duplicate".to_owned(), "snapshot_superseded".to_owned())
        );
        assert!(!has_snapshot_import_origin(conn, 1).unwrap());
        assert_eq!(crate::advance_processed_frontier(conn).unwrap(), 1);

        // A retained row is excluded even if it still has the isolation reason.
        let make_wire = |payload: &PrivatePayload, mut envelope: crate::Envelope| {
            let plain = crate::serialize_authenticated_payload(payload, Some(&compaction)).unwrap();
            let sealed = encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
            envelope.ciphertext = [sealed.nonce.as_slice(), &sealed.ciphertext].concat();
            serde_json::to_vec(&envelope).unwrap()
        };
        let missing = crate::ConversationId::new();
        let source = crate::ConversationId::new();
        let metadata_for = |id| {
            PrivatePayload::RcsConversationMetadata(crate::RcsConversationMetadata {
                conversation_id: id,
                transport: crate::RcsConversationTransport::Rcs,
                rcs_encryption: Some(true),
                rcs_history_gap: false,
                logical_revision: 1,
                writer_device_id: producer.to_string(),
            })
        };
        let mut bad_auth = envelope.clone();
        *bad_auth.ciphertext.last_mut().unwrap() ^= 1;
        let mut mismatch = envelope.clone();
        mismatch.compaction.as_mut().unwrap().key[0] ^= 1;
        let mut wrong_vault = envelope.clone();
        wrong_vault.vault_id = crate::VaultId::new();
        let wrong_vault = make_wire(&payload, wrong_vault);
        let mut no_compaction = envelope.clone();
        no_compaction.compaction = None;
        let reported = PrivatePayload::RcsMessageReported {
            message_id: crate::MessageId::new(),
            rcs_reported: true,
        };
        let status = PrivatePayload::RcsMessageStatus {
            message_id: crate::MessageId::new(),
            status: crate::RcsMessageStatus::Delivered,
            rcs_reported: true,
        };
        let rows = [
            (2, make_wire(&metadata_for(missing), envelope.clone())),
            (3, serde_json::to_vec(&bad_auth).unwrap()),
            (4, serde_json::to_vec(&mismatch).unwrap()),
            (5, wrong_vault),
            (6, serde_json::to_vec(&no_compaction).unwrap()),
            (7, serde_json::to_vec(&envelope).unwrap()),
            (8, make_wire(&reported, envelope.clone())),
            (9, make_wire(&status, envelope.clone())),
            (10, make_wire(&metadata_for(source), envelope.clone())),
            (11, serde_json::to_vec(&envelope).unwrap()),
            (31, serde_json::to_vec(&envelope).unwrap()),
        ];
        conn.execute(
            "UPDATE projection_generations SET high_water=20 WHERE generation=1",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_retained(generation,cursor) VALUES(1,7)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            params![source.to_string(), conversation_id.to_string()],
        )
        .unwrap();
        for (cursor, wire) in rows {
            conn.execute("INSERT INTO journal(cursor,wire,status,reason) VALUES(?,?,'pending','snapshot_rcs_isolated')", params![cursor, wire]).unwrap();
            conn.execute(
                "INSERT INTO metadata(k,v) VALUES(?,'1')",
                [origin_key(cursor)],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE projection_generations SET state='failed' WHERE generation=1",
            [],
        )
        .unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 0);
        conn.execute(
            "UPDATE projection_generations SET state='staging' WHERE generation=1",
            [],
        )
        .unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 0);
        for cursor in [8, 9, 11] {
            assert_eq!(
                conn.query_row("SELECT status FROM journal WHERE cursor=?", [cursor], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "pending"
            );
        }
        conn.execute(
            "UPDATE projection_generations SET state='promoted' WHERE generation=1",
            [],
        )
        .unwrap();
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        // A locked epoch is scanned but not released; reset after keys arrive revisits it.
        let empty_keys = std::collections::BTreeMap::new();
        let locked = Ctx {
            vault_id,
            device_id: producer,
            keys: &empty_keys,
            active_epoch: None,
        };
        assert_eq!(supersede_omitted_rcs_metadata(conn, &locked, 1).unwrap(), 0);
        assert_eq!(
            crate::get_meta(conn, "rcs_metadata_supersede_scan:1")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            supersede_omitted_rcs_metadata(conn, &locked, 20).unwrap(),
            0
        );
        assert_eq!(
            supersede_omitted_rcs_metadata(conn, &locked, 20).unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT status FROM journal WHERE cursor=11", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "pending"
        );
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        for _ in 0..7 {
            assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 1).unwrap(), 0);
        }
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 1).unwrap(), 0);
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 1).unwrap(), 1);
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 1).unwrap(), 0);
        assert_eq!(
            crate::get_meta(conn, "rcs_metadata_supersede_scan:1")
                .unwrap()
                .as_deref(),
            Some("done")
        );
        for cursor in 2..=10 {
            assert_eq!(
                conn.query_row("SELECT status FROM journal WHERE cursor=?", [cursor], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "pending"
            );
            assert!(has_snapshot_import_origin(conn, cursor).unwrap());
        }
        assert_eq!(
            conn.query_row("SELECT status FROM journal WHERE cursor=31", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "pending"
        );
        assert!(has_snapshot_import_origin(conn, 31).unwrap());
        assert_eq!(
            conn.query_row("SELECT status FROM journal WHERE cursor=?", [11_i64], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "duplicate"
        );
        assert!(!has_snapshot_import_origin(conn, 11).unwrap());
        conn.execute(
            "INSERT INTO rcs_conversation_metadata(conversation_id,transport,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence) SELECT ?1,transport,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence FROM rcs_conversation_metadata WHERE conversation_id=?2",
            params![source.to_string(), conversation_id.to_string()],
        ).unwrap();
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 1);
        assert_eq!(
            conn.query_row("SELECT status FROM journal WHERE cursor=10", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "duplicate"
        );
        assert!(!has_snapshot_import_origin(conn, 10).unwrap());
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 0);
        // Done is a latch; a new generation, or explicit reset, starts scanning from the start.
        conn.execute(
            "UPDATE journal SET status='pending',reason='snapshot_rcs_isolated' WHERE cursor=11",
            [],
        )
        .unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 0);
        conn.execute("INSERT INTO projection_generations(generation,high_water,state) VALUES(2,20,'staging')", []).unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 0);
        conn.execute(
            "UPDATE projection_generations SET state='promoted' WHERE generation=2",
            [],
        )
        .unwrap();
        // Generation 2 retains cursor 7, just like the original generation.
        conn.execute(
            "INSERT INTO projection_retained(generation,cursor) VALUES(2,7)",
            [],
        )
        .unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 1);
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 0);
        conn.execute(
            "UPDATE journal SET status='pending',reason='snapshot_rcs_isolated' WHERE cursor=11",
            [],
        )
        .unwrap();
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 1);
        let tx = conn.transaction().unwrap();
        tx.execute(
            "UPDATE journal SET status='pending',reason='snapshot_rcs_isolated' WHERE cursor=11",
            [],
        )
        .unwrap();
        reset_rcs_metadata_supersede_scan(&tx).unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(&tx, &ctx, 20).unwrap(), 1);
        tx.rollback().unwrap();
        assert_eq!(
            conn.query_row("SELECT status FROM journal WHERE cursor=11", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "duplicate"
        );
        conn.execute(
            "UPDATE journal SET status='pending',reason='snapshot_rcs_isolated' WHERE cursor=11",
            [],
        )
        .unwrap();
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        store.keys.clear();
        let (conn, locked_ctx) = store.parts();
        assert_eq!(
            supersede_omitted_rcs_metadata(conn, &locked_ctx, 20).unwrap(),
            0
        );
        assert_eq!(
            supersede_omitted_rcs_metadata(conn, &locked_ctx, 20).unwrap(),
            0
        );
        drop(store);
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let mut store = client.lock().unwrap();
        let (conn, ctx) = store.parts();
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        assert_eq!(supersede_omitted_rcs_metadata(conn, &ctx, 20).unwrap(), 1);
        conn.execute(
            "UPDATE journal SET status='pending',reason='snapshot_rcs_isolated' WHERE cursor=11",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO metadata(k,v) VALUES('snapshot_import_origin:11','1')",
            [],
        )
        .unwrap();
        reset_rcs_metadata_supersede_scan(conn).unwrap();
        conn.execute_batch("CREATE TEMP TRIGGER fail_origin_delete BEFORE DELETE ON metadata WHEN OLD.k='snapshot_import_origin:11' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        assert!(supersede_omitted_rcs_metadata(conn, &ctx, 20).is_err());
        assert_eq!(
            conn.query_row("SELECT status FROM journal WHERE cursor=11", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "pending"
        );
        assert!(has_snapshot_import_origin(conn, 11).unwrap());
        assert_eq!(
            crate::get_meta(conn, "rcs_metadata_supersede_scan:2").unwrap(),
            None
        );
        conn.execute_batch("DROP TRIGGER fail_origin_delete")
            .unwrap();
    }

    #[test]
    fn origin_gc_removes_only_resolved_or_absent_journal_origins_across_reopen() {
        let directory = tempfile::TempDir::new().unwrap();
        let config = crate::ClientConfig {
            database_path: directory.path().join("origin-gc.db"),
            vault_id: crate::VaultId::new(),
            device_id: crate::DeviceId::new(),
        };
        {
            let client =
                Client::open(config.clone(), crate::DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
            let store = client.lock().unwrap();
            store
                .conn
                .execute_batch(
                    "INSERT INTO journal(cursor,wire,status) VALUES(1,X'01','pending'),(2,X'02','duplicate');
                     INSERT INTO metadata(k,v) VALUES
                       ('snapshot_import_origin:1','1'),
                       ('snapshot_import_origin:2','1'),
                       ('snapshot_import_origin:3','1');",
                )
                .unwrap();
            collect_garbage(&store.conn).unwrap();
            let origins: Vec<String> = store
                .conn
                .prepare("SELECT k FROM metadata WHERE k>=? AND k<? ORDER BY k")
                .unwrap()
                .query_map(
                    params![
                        SNAPSHOT_IMPORT_ORIGIN_PREFIX,
                        SNAPSHOT_IMPORT_ORIGIN_UPPER_BOUND
                    ],
                    |row| row.get(0),
                )
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(origins, ["snapshot_import_origin:1"]);
        }
        let client = Client::open(config, crate::DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        let store = client.lock().unwrap();
        for _ in 0..4 {
            collect_garbage(&store.conn).unwrap();
        }
        let held: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM metadata WHERE k='snapshot_import_origin:1')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(held, "unresolved pending origin must survive GC and reopen");
    }

    #[test]
    fn reopening_current_schema_keeps_in_flight_generations() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);")
            .unwrap();
        initialize(&conn).unwrap();
        conn.execute("DELETE FROM metadata WHERE k=?", [REPAIR_LATCH])
            .unwrap();
        on_publish(&conn, 1, 5, true, 3).unwrap();
        drained(&conn, 1).unwrap();
        on_publish(&conn, 2, 6, true, 3).unwrap();
        // Generation 1 was superseded by 2, which is still draining.
        initialize(&conn).unwrap();
        assert_eq!(
            states(&conn),
            [(1, "superseded".into(), None), (2, "draining".into(), None)]
        );
        assert!(is_draining(&conn, 2).unwrap());
        assert_eq!(latch(&conn), None);
    }
}
