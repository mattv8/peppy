//! Local tables, indexes and search triggers for network conversation records (ADR §3, A1, A3,
//! A10, B1). Created by `migrate_67` in every `initialize` arm, so fresh and upgraded databases
//! converge on the same shape.

use crate::Error;
use rusqlite::Connection;

pub(crate) const NETWORKS_MIGRATION_67: &str = "
CREATE TABLE IF NOT EXISTS network_capabilities(
 device_id TEXT PRIMARY KEY, version INTEGER NOT NULL, key_epoch INTEGER NOT NULL,
 producer_sequence INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS network_connector_registrations(
 connector_device_id TEXT NOT NULL, cursor INTEGER NOT NULL, networks_json TEXT NOT NULL,
 revoked INTEGER NOT NULL CHECK(revoked IN (0,1)), producer_device_id TEXT NOT NULL,
 PRIMARY KEY(connector_device_id, cursor)
);
CREATE TABLE IF NOT EXISTS network_accounts(
 network TEXT NOT NULL, account_id TEXT NOT NULL, producer_device_id TEXT NOT NULL,
 display_name TEXT NOT NULL, state TEXT NOT NULL, observed_at_ms INTEGER NOT NULL,
 producer_sequence INTEGER NOT NULL, authorized_by_cursor INTEGER NOT NULL,
 PRIMARY KEY(network, account_id)
);
CREATE TABLE IF NOT EXISTS network_conversations(
 conversation_id TEXT PRIMARY KEY, network TEXT NOT NULL, account_id TEXT NOT NULL,
 producer_device_id TEXT NOT NULL, remote_ref TEXT NOT NULL,
 kind TEXT NOT NULL CHECK(kind IN ('direct','group')), title TEXT NOT NULL,
 participants_json TEXT NOT NULL, ephemeral_timer_s INTEGER, updated_at_ms INTEGER NOT NULL,
 producer_sequence INTEGER NOT NULL, authorized_by_cursor INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS network_messages(
 local_order INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT NOT NULL UNIQUE,
 conversation_id TEXT NOT NULL, network TEXT NOT NULL, account_id TEXT NOT NULL,
 producer_device_id TEXT NOT NULL, remote_id TEXT NOT NULL, request_id TEXT,
 direction TEXT NOT NULL CHECK(direction IN ('incoming','outgoing')),
 sender_ref TEXT NOT NULL, sender_name TEXT, body TEXT NOT NULL, reply_to_remote_id TEXT,
 sent_at_ms INTEGER NOT NULL, attachments_json TEXT NOT NULL,
 placeholder TEXT NOT NULL, imported INTEGER NOT NULL CHECK(imported IN (0,1)),
 deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0,1)),
 edited INTEGER NOT NULL DEFAULT 0 CHECK(edited IN (0,1)),
 update_at_ms INTEGER NOT NULL DEFAULT 0, update_producer_device_id TEXT NOT NULL DEFAULT '',
 update_sequence INTEGER NOT NULL DEFAULT 0, authorized_by_cursor INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS network_messages_conversation
 ON network_messages(conversation_id, sent_at_ms, local_order);
CREATE INDEX IF NOT EXISTS network_messages_request
 ON network_messages(request_id) WHERE request_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS network_reactions(
 message_id TEXT PRIMARY KEY, producer_device_id TEXT NOT NULL, reactions_json TEXT NOT NULL,
 observed_at_ms INTEGER NOT NULL, producer_sequence INTEGER NOT NULL,
 authorized_by_cursor INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS network_read_watermarks(
 conversation_id TEXT PRIMARY KEY, read_through_sort_ms INTEGER NOT NULL,
 read_through_message_id TEXT NOT NULL, writer_device_id TEXT NOT NULL,
 producer_device_id TEXT NOT NULL, producer_sequence INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS network_send_requests(
 request_id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, network TEXT NOT NULL,
 account_id TEXT NOT NULL, connector_device_id TEXT NOT NULL, body TEXT NOT NULL,
 reply_to_message_id TEXT, requested_at_ms INTEGER NOT NULL, requester_device_id TEXT NOT NULL,
 key_epoch INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('sending','sent','failed','unknown','not_sent')),
 refusal TEXT, remote_id TEXT, updated_at_ms INTEGER NOT NULL,
 from_snapshot INTEGER NOT NULL DEFAULT 0 CHECK(from_snapshot IN (0,1))
);
CREATE TABLE IF NOT EXISTS network_send_attempts(
 request_id TEXT PRIMARY KEY, begun_at_ms INTEGER NOT NULL, finished_at_ms INTEGER, outcome TEXT
);
CREATE TABLE IF NOT EXISTS network_media_local(
 message_id TEXT NOT NULL, slot INTEGER NOT NULL, prepared_attachment_id TEXT NOT NULL,
 PRIMARY KEY(message_id, slot)
);
CREATE TRIGGER IF NOT EXISTS network_messages_search_insert AFTER INSERT ON network_messages
WHEN new.deleted = 0 BEGIN
  INSERT INTO local_search_fts(rowid,kind,target_id,conversation_id,title,body,timestamp)
  VALUES(-new.local_order,'network_message',new.message_id,new.conversation_id,COALESCE(new.sender_name,''),new.body,new.sent_at_ms);
  UPDATE metadata SET v=CAST(v AS INTEGER)+1 WHERE k='search_generation';
END;
CREATE TRIGGER IF NOT EXISTS network_messages_search_update
AFTER UPDATE OF body,sender_name,sent_at_ms,conversation_id,deleted ON network_messages BEGIN
  DELETE FROM local_search_fts WHERE rowid=-old.local_order;
  INSERT INTO local_search_fts(rowid,kind,target_id,conversation_id,title,body,timestamp)
  SELECT -new.local_order,'network_message',new.message_id,new.conversation_id,COALESCE(new.sender_name,''),new.body,new.sent_at_ms
  WHERE new.deleted = 0;
  UPDATE metadata SET v=CAST(v AS INTEGER)+1 WHERE k='search_generation';
END;
CREATE TRIGGER IF NOT EXISTS network_messages_search_delete AFTER DELETE ON network_messages BEGIN
  DELETE FROM local_search_fts WHERE rowid=-old.local_order;
  UPDATE metadata SET v=CAST(v AS INTEGER)+1 WHERE k='search_generation';
END;
";

/// Creates the network record tables, indexes and search triggers. Idempotent.
pub(crate) fn migrate_67(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(NETWORKS_MIGRATION_67)?;
    Ok(())
}

/// The live network attachment references: one row per slot of a non-deleted message that names
/// an attachment. Maintained by `apply` on every write that changes `attachments_json` or
/// `deleted` (`sync_attachment_refs`), so retention can ask "is this attachment referenced?" with
/// an index probe instead of scanning JSON.
pub(crate) const NETWORK_ATTACHMENT_REFS_SQL: &str = "
CREATE TABLE IF NOT EXISTS network_attachment_refs(
 message_id TEXT NOT NULL, slot INTEGER NOT NULL, attachment_id TEXT NOT NULL,
 PRIMARY KEY(message_id, slot)
);
CREATE INDEX IF NOT EXISTS network_attachment_refs_attachment
 ON network_attachment_refs(attachment_id);
CREATE TRIGGER IF NOT EXISTS network_attachment_ref_candidate_delete
AFTER DELETE ON network_attachment_refs BEGIN
  INSERT INTO attachment_retention_lifecycle_candidates(use_id)
  SELECT use_id FROM attachment_retention_uses
  WHERE attachment_id=OLD.attachment_id AND kind='message_history'
    AND registered=1 AND released=0 AND suppressed=0
  ON CONFLICT(use_id) DO UPDATE SET due_at=0;
END;
";

/// Creates the reference relation and its lifecycle trigger, and backfills it once from the live
/// rows. It runs on every open after `attachment_retention::initialize`, so the candidate table it
/// writes to exists. The backfill is guarded by a metadata flag, as the retention seeding is.
pub(crate) fn ensure_attachment_refs(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(NETWORK_ATTACHMENT_REFS_SQL)?;
    let seeded: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM metadata WHERE k='network_attachment_refs_seeded')",
        [],
        |row| row.get(0),
    )?;
    if !seeded {
        conn.execute_batch(
            "INSERT OR IGNORE INTO network_attachment_refs(message_id,slot,attachment_id)
             SELECT m.message_id,CAST(json_extract(j.value,'$.slot') AS INTEGER),json_extract(j.value,'$.attachment_id')
             FROM network_messages m, json_each(m.attachments_json) j
             WHERE m.deleted=0 AND json_extract(j.value,'$.attachment_id') IS NOT NULL;
             INSERT OR IGNORE INTO metadata(k,v) VALUES('network_attachment_refs_seeded','1');",
        )?;
    }
    Ok(())
}
