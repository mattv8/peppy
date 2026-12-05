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

/// Quarantine the pre-authentication network projection without removing its custody roots.
/// The caller owns the schema-version transaction.
pub(crate) fn migrate_68(conn: &Connection) -> Result<(), Error> {
    ensure_attachment_refs(conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS legacy_network_connector_registrations AS SELECT * FROM network_connector_registrations WHERE 0;
         CREATE TABLE IF NOT EXISTS legacy_network_accounts AS SELECT * FROM network_accounts WHERE 0;
         CREATE TABLE IF NOT EXISTS legacy_network_conversations AS SELECT * FROM network_conversations WHERE 0;
         CREATE TABLE IF NOT EXISTS legacy_network_messages AS SELECT * FROM network_messages WHERE 0;
         CREATE TABLE IF NOT EXISTS legacy_network_reactions AS SELECT * FROM network_reactions WHERE 0;
         CREATE TABLE IF NOT EXISTS legacy_network_read_watermarks AS SELECT * FROM network_read_watermarks WHERE 0;
         INSERT INTO legacy_network_connector_registrations SELECT * FROM network_connector_registrations;
         INSERT INTO legacy_network_accounts SELECT * FROM network_accounts;
         INSERT INTO legacy_network_conversations SELECT * FROM network_conversations;
         INSERT INTO legacy_network_messages SELECT * FROM network_messages;
         INSERT INTO legacy_network_reactions SELECT * FROM network_reactions;
         INSERT INTO legacy_network_read_watermarks SELECT * FROM network_read_watermarks;

         -- Synthetic non-UUID message IDs keep legacy attachments rooted even when a newly
         -- authenticated message with the same real ID replaces its live reference.
         INSERT INTO network_attachment_refs(message_id,slot,attachment_id)
         SELECT 'legacy-ref:' || rowid, 0, attachment_id FROM network_attachment_refs;
         INSERT INTO network_attachment_refs(message_id,slot,attachment_id)
         SELECT 'legacy-media:' || rowid, 0, prepared_attachment_id FROM network_media_local;
         DELETE FROM network_media_local;

         UPDATE network_send_requests SET from_snapshot=1
         WHERE state='sending' AND from_snapshot=0
           AND NOT EXISTS(SELECT 1 FROM network_send_attempts a WHERE a.request_id=network_send_requests.request_id);
         DELETE FROM banner_candidates WHERE kind='network_message'
           AND id IN (SELECT message_id FROM legacy_network_messages);
         DELETE FROM network_reactions;
         DELETE FROM network_read_watermarks;
         DELETE FROM network_messages;
         DELETE FROM network_conversations;
         DELETE FROM network_accounts;
         DELETE FROM network_connector_registrations;",
    )?;
    Ok(())
}

/// Live message attachment references and conservative legacy custody roots. Live slots are
/// maintained by `sync_attachment_refs`; legacy roots use non-message IDs and remain protected.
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
/// rows. The trigger runs only after retention initialization; the backfill is metadata-guarded.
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

#[cfg(test)]
mod migration_tests {
    use crate::{Client, ClientConfig, DatabaseKey, DeviceId, VaultId};

    #[test]
    fn media_authority_tracks_exact_parent_slot_and_current_registration() {
        let dir = tempfile::tempdir().unwrap();
        let device = DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("authority.db"),
                vault_id: VaultId::new(),
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let message = crate::MessageId::new();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO network_connector_registrations VALUES(?1,1,'[\"net\"]',0,?1)",
                    [device.to_string()],
                )
                .unwrap();
            store.conn.execute(
                "INSERT INTO network_messages(message_id,conversation_id,network,account_id,producer_device_id,remote_id,direction,sender_ref,body,sent_at_ms,attachments_json,placeholder,imported,authorized_by_cursor) VALUES(?1,'conv','net','acct',?2,'remote','incoming','sender','body',1,?3,'none',0,1)",
                rusqlite::params![message.to_string(), device.to_string(), r#"[{"slot":0,"attachment_id":null,"media_type":"image/png","name":"photo","byte_size":1,"state":"pending"}]"#],
            ).unwrap();
        }
        let permitted = |slot, network, account| {
            client
                .network_media_authorized(message, slot, network, account)
                .unwrap()
        };
        assert!(permitted(0, "net", "acct"));
        assert!(!permitted(1, "net", "acct"));
        assert!(!permitted(0, "net", "other"));
        assert!(!permitted(0, "other", "acct"));
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO network_connector_registrations VALUES(?1,2,'[\"other\"]',0,?1)",
                    [device.to_string()],
                )
                .unwrap();
        }
        assert!(!permitted(0, "net", "acct"));
    }

    #[test]
    fn v67_network_authority_is_quarantined_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let config = ClientConfig {
            database_path: dir.path().join("migration.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        };
        let open = || Client::open(config.clone(), DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        let client = open();
        {
            let store = client.lock().unwrap();
            store.conn.execute_batch(
                "UPDATE schema_meta SET version=67;
                 INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen)
                 VALUES('carrier','carrier-conv','carrier-device',1,'{}',0);
                 INSERT INTO network_connector_registrations VALUES('device',1,'[]',0,'device');
                 INSERT INTO network_accounts VALUES('net','acct','device','name','ready',1,1,1);
                 INSERT INTO network_conversations VALUES('conv','net','acct','device','remote','direct','title','[]',NULL,1,1,1);
                 INSERT INTO network_messages(message_id,conversation_id,network,account_id,producer_device_id,remote_id,direction,sender_ref,body,sent_at_ms,attachments_json,placeholder,imported,authorized_by_cursor)
                 VALUES('msg','conv','net','acct','device','remote','incoming','sender','body',1,'[]','',0,1);
                 INSERT INTO network_reactions VALUES('msg','device','[]',1,1,1);
                 INSERT INTO network_read_watermarks VALUES('conv',1,'msg','device','device',1);
                 INSERT INTO network_attachment_refs VALUES('msg',0,'attachment');
                 INSERT INTO network_media_local VALUES('msg',0,'prepared');
                 INSERT INTO network_send_requests(request_id,conversation_id,network,account_id,connector_device_id,body,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms)
                 VALUES('unattempted','conv','net','acct','device','body',1,'device',1,'sending',1),
                       ('attempted','conv','net','acct','device','body',1,'device',1,'sending',1);
                 INSERT INTO network_send_attempts VALUES('attempted',1,NULL,NULL);
                 INSERT INTO banner_candidates(id,kind,conversation_id,title,body,created_at) VALUES('msg','network_message','conv','title','body',1);",
            ).unwrap();
        }
        drop(client);
        let client = open();
        {
            let store = client.lock().unwrap();
            for table in [
                "network_connector_registrations",
                "network_accounts",
                "network_conversations",
                "network_messages",
                "network_reactions",
                "network_read_watermarks",
            ] {
                let live: i64 = store
                    .conn
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                let archived: i64 = store
                    .conn
                    .query_row(&format!("SELECT count(*) FROM legacy_{table}"), [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!((live, archived), (0, 1), "{table}");
            }
            let scalar =
                |sql: &str| -> i64 { store.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
            assert_eq!(
                super::super::store::authorizing_registration(&store.conn, "device", "net", 2)
                    .unwrap(),
                None
            );
            assert_eq!(
                scalar(
                    "SELECT from_snapshot FROM network_send_requests WHERE request_id='unattempted'"
                ),
                1
            );
            assert_eq!(
                scalar(
                    "SELECT from_snapshot FROM network_send_requests WHERE request_id='attempted'"
                ),
                0
            );
            assert_eq!(scalar("SELECT count(*) FROM network_send_attempts"), 1);
            assert_eq!(scalar("SELECT count(*) FROM network_media_local"), 0);
            assert_eq!(
                scalar("SELECT count(*) FROM messages WHERE id='carrier'"),
                1
            );
            assert_eq!(
                scalar("SELECT count(*) FROM local_search_fts WHERE local_search_fts MATCH 'body'"),
                0
            );
            assert_eq!(
                scalar("SELECT count(*) FROM banner_candidates WHERE id='msg'"),
                0
            );
            store.conn.execute_batch(
                "INSERT INTO network_messages(message_id,conversation_id,network,account_id,producer_device_id,remote_id,direction,sender_ref,body,sent_at_ms,attachments_json,placeholder,imported,authorized_by_cursor)
                 VALUES('msg','conv','net','acct','device','remote','incoming','sender','new',2,'[]','',0,2);"
            ).unwrap();
            super::super::apply::sync_attachment_refs(&store.conn, "msg").unwrap();
            store
                .conn
                .execute("DELETE FROM network_media_local WHERE message_id='msg'", [])
                .unwrap();
            assert_eq!(
                scalar(
                    "SELECT count(*) FROM network_attachment_refs WHERE attachment_id='attachment'"
                ),
                1
            );
            assert_eq!(
                scalar(
                    "SELECT count(*) FROM network_attachment_refs WHERE attachment_id='prepared'"
                ),
                1
            );
        }
        drop(client);
        let client = open();
        assert_eq!(
            client
                .lock()
                .unwrap()
                .conn
                .query_row("SELECT count(*) FROM legacy_network_messages", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
}
