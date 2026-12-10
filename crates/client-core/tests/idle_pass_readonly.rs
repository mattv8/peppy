use crate::common::{
    AttachmentId, AttachmentUseKind, CommandId, Cursor, DB_KEY, DeviceId, Error, MessageId, Vault,
    config, unlocked,
};
use rusqlite::{Connection, OpenFlags};
use tempfile::TempDir;

fn data_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn idle_maintenance_does_not_write_and_changed_capability_does() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "idle", &vault);
    let client = unlocked(&cfg, &vault);
    let observer =
        Connection::open_with_flags(&cfg.database_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    observer
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();

    client.set_server_compaction_state(false, false).unwrap();
    client.set_server_origin_tags_supported(false).unwrap();
    client.publish_send_cancellation_capability(true).unwrap();
    client.publish_phone_rules_capability(1_000).unwrap();
    client.retire_swallowed_commands().unwrap();
    client.mark_attachment_retention_reconciled().unwrap();
    // Publishing creates outbox entries, so advance compaction backfill before measuring.
    client.set_server_compaction_state(false, false).unwrap();
    client.apply_pending(100).unwrap();
    let version = data_version(&observer);
    let locker = Connection::open(&cfg.database_path).unwrap();
    locker
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4; PRAGMA busy_timeout=0; BEGIN IMMEDIATE;"
        ))
        .unwrap();
    for _ in 0..2 {
        client.apply_pending(100).unwrap();
        client.set_server_compaction_supported(false).unwrap();
        client.set_server_origin_tags_supported(false).unwrap();
        client.set_server_compaction_state(false, false).unwrap();
        client.publish_send_cancellation_capability(true).unwrap();
        client.publish_phone_rules_capability(1_000).unwrap();
        client.process_pending_send_cancellations().unwrap();
        client.retire_swallowed_commands().unwrap();
        client
            .retire_unattempted_commands_from_producers(&[DeviceId::new()])
            .unwrap();
        client.prepare_attachment_retention_operations(10).unwrap();
        client.mark_attachment_retention_reconciled().unwrap();
    }
    assert_eq!(data_version(&observer), version);
    locker.execute_batch("ROLLBACK").unwrap();

    client.set_server_origin_tags_supported(true).unwrap();
    assert_ne!(data_version(&observer), version);
    let version = data_version(&observer);
    client.publish_send_cancellation_capability(false).unwrap();
    assert_ne!(data_version(&observer), version);
    let version = data_version(&observer);
    client.set_server_compaction_state(true, true).unwrap();
    assert_ne!(data_version(&observer), version);
}

#[test]
fn reconciliation_updates_readiness_and_refuses_missing_uses() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "reconcile", &vault);
    let client = unlocked(&cfg, &vault);
    client
        .invalidate_attachment_retention_reconciliation()
        .unwrap();
    client.mark_attachment_retention_reconciled().unwrap();
    let raw = Connection::open(&cfg.database_path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    raw.execute_batch(&format!(
        "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
    ))
    .unwrap();
    let required: bool = raw
        .query_row(
            "SELECT reconciliation_required FROM attachment_retention_readiness WHERE id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!required);
    client
        .begin_attachment_retention_use(AttachmentId::new(), AttachmentUseKind::MessageHistory)
        .unwrap();
    client
        .invalidate_attachment_retention_reconciliation()
        .unwrap();
    raw.execute_batch("UPDATE attachment_retention_uses SET reconciliation_required=1;")
        .unwrap();
    assert!(matches!(
        client.mark_attachment_retention_reconciled(),
        Err(Error::Conflict)
    ));
}

#[test]
fn apply_processes_new_records_and_counts_locked_epochs() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let sender = unlocked(&config(&dir, "sender", &vault), &vault);
    let cfg = config(&dir, "receiver", &vault);
    let receiver = unlocked(&cfg, &vault);
    sender.publish_send_cancellation_capability(true).unwrap();
    let event = sender.pending_outbox().unwrap().into_iter().next().unwrap();
    receiver.ingest(&event, Cursor(1)).unwrap();
    assert_eq!(receiver.apply_pending(100).unwrap().applied, 1);

    let raw = Connection::open(&cfg.database_path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    raw.execute_batch(&format!(
        "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;
         INSERT INTO journal(cursor,key_epoch,wire,status) VALUES(2,999,X'00','pending');
         UPDATE metadata SET v='2' WHERE k IN ('receive_cursor','processed_cursor');"
    ))
    .unwrap();
    // Matching processed and received frontiers forces the read-only fast path;
    // the independent write lock ensures that no transaction is opened.
    raw.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(receiver.apply_pending(100).unwrap().waiting_for_keys, 1);
    raw.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn normally_ingested_locked_epoch_reports_waiting_and_frontiers() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let locked_epoch = Vault::epoch(vault.id, 2);
    let sender = unlocked(&config(&dir, "locked-sender", &locked_epoch), &locked_epoch);
    let receiver = unlocked(&config(&dir, "locked-receiver", &vault), &vault);
    sender.publish_send_cancellation_capability(true).unwrap();
    let event = sender.pending_outbox().unwrap().into_iter().next().unwrap();
    receiver.ingest(&event, Cursor(1)).unwrap();

    let report = receiver.apply_pending(100).unwrap();
    assert_eq!(report.applied, 0);
    assert_eq!(report.waiting_for_keys, 1);
    let progress = receiver.replay_progress().unwrap();
    assert_eq!(progress.received_through, Cursor(1));
    assert_eq!(progress.processed_through, Cursor(0));
    assert_eq!(progress.waiting_for_keys, 1);
}

#[test]
fn swallowed_command_is_still_retired() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "swallowed", &vault);
    let client = unlocked(&cfg, &vault);
    client.set_server_compaction_state(true, true).unwrap();
    let raw = Connection::open(&cfg.database_path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    raw.execute_batch(&format!(
        "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
    ))
    .unwrap();
    let command = CommandId::new();
    raw.execute(
        "INSERT INTO commands(command_id,message_id,gateway_device_id) VALUES(?,?,?)",
        rusqlite::params![
            command.to_string(),
            MessageId::new().to_string(),
            cfg.device_id.to_string()
        ],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,retired,historical) VALUES(?,1,'sim','{}',0,1)",
        [command.to_string()],
    )
    .unwrap();
    assert_eq!(client.retire_swallowed_commands().unwrap(), 1);
    let retired: bool = raw
        .query_row(
            "SELECT retired FROM command_ledger WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(retired);
}
