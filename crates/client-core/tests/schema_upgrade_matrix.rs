//! Upgrade matrix: every supported historical SQLCipher layout must open at the current schema
//! version and converge to the same table, column, and index shape as a fresh database.
use crate::common::*;
use peppy_client_core::{Client, DatabaseKey, Error};
use rusqlite::Connection;
use std::collections::BTreeSet;
use tempfile::TempDir;

const CURRENT_SCHEMA_VERSION: i64 = 68;

fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn config_at(directory: &TempDir, file: &str) -> ClientConfig {
    ClientConfig {
        database_path: directory.path().join(file),
        vault_id: VaultId(uuid::Uuid::parse_str("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").unwrap()),
        device_id: DeviceId(uuid::Uuid::parse_str("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").unwrap()),
    }
}

fn raw_connection(path: &std::path::Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();
    connection
}

fn schema_version(connection: &Connection) -> i64 {
    connection
        .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
        .unwrap()
}

/// Flattens every user table, column, and index name into one comparable set.
fn schema_shape(connection: &Connection) -> BTreeSet<String> {
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut shape = BTreeSet::new();
    for table in tables {
        let columns: Vec<String> = connection
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        shape.insert(format!("table {table}"));
        for column in columns {
            shape.insert(format!("column {table}.{column}"));
        }
    }
    let indexes: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    shape.extend(indexes.into_iter().map(|index| format!("index {index}")));
    shape
}

/// The merge migration's definitions, including triggers and the effective-column default.
fn merge_schema_shape(connection: &Connection) -> BTreeSet<String> {
    let mut shape: BTreeSet<String> = connection
        .prepare(
            "SELECT type || ' ' || name || ' ' || sql FROM sqlite_master
             WHERE name IN ('conversation_merges','conversation_merges_target',
                 'conversation_merge_jobs','conversation_counterparts',
                 'conversation_merge_job_members','conversation_message_counts',
                 'conversation_counterparts_address','conversation_counterpart_messages',
                 'conversation_counterpart_unresolved','conversation_counterpart_unresolved_conversation',
                 'messages_effective_conversation','messages_effective_chronological',
                 'messages_effective_sort','messages_effective_default',
                 'messages_effective_latest_mms','messages_effective_latest_mms_context',
                 'conversation_own_address_insert','conversation_own_address_update',
                 'conversation_counts_insert','conversation_counts_delete',
                 'conversation_processed_insert','conversation_processed_delete',
                 'rcs_mirror_ids_conversation')",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let column: String = connection
        .query_row(
            "SELECT type || ':' || \"notnull\" || ':' || COALESCE(dflt_value,'<null>') FROM pragma_table_info('messages') WHERE name='effective_conversation_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    shape.insert(format!("messages.effective_conversation_id {column}"));
    assert_eq!(shape.len(), 24, "missing merge schema objects");
    shape
}

fn fresh_shape() -> BTreeSet<String> {
    let directory = TempDir::new().unwrap();
    let config = config_at(&directory, "fresh.db");
    drop(open(&config));
    let connection = raw_connection(&config.database_path);
    assert_eq!(schema_version(&connection), CURRENT_SCHEMA_VERSION);
    schema_shape(&connection)
}

#[test]
fn thumbnail_lookup_index_is_installed_on_reopen() {
    let directory = TempDir::new().unwrap();
    let config = config_at(&directory, "thumbnail.db");
    drop(open(&config));
    {
        let connection = raw_connection(&config.database_path);
        connection
            .execute_batch("DROP INDEX IF EXISTS mms_acquisition_parts_thumbnail")
            .unwrap();
    }
    drop(open(&config));
    let connection = raw_connection(&config.database_path);
    let detail: String = connection
        .query_row(
            "EXPLAIN QUERY PLAN SELECT 1 FROM mms_acquisition_parts WHERE thumbnail_attachment_id=?",
            ["attachment"],
            |row| row.get(3),
        )
        .unwrap();
    assert!(
        detail.contains("mms_acquisition_parts_thumbnail"),
        "{detail}"
    );
}

/// Copies a historical fixture, proves its source version, opens it with the current code, and
/// returns the upgraded shape. The returned directory keeps the upgraded database alive.
fn upgrade_fixture(name: &str, source_version: i64) -> (TempDir, ClientConfig, BTreeSet<String>) {
    let directory = TempDir::new().unwrap();
    let config = config_at(&directory, "upgrade.db");
    std::fs::copy(fixture_path(name), &config.database_path).unwrap();
    {
        let source = raw_connection(&config.database_path);
        assert_eq!(schema_version(&source), source_version, "{name}");
    }
    drop(open(&config));
    let upgraded = raw_connection(&config.database_path);
    assert_eq!(schema_version(&upgraded), CURRENT_SCHEMA_VERSION, "{name}");
    let fresh_directory = TempDir::new().unwrap();
    let fresh_config = config_at(&fresh_directory, "fresh.db");
    drop(open(&fresh_config));
    let fresh = raw_connection(&fresh_config.database_path);
    assert_eq!(
        merge_schema_shape(&upgraded),
        merge_schema_shape(&fresh),
        "{name}"
    );
    let shape = schema_shape(&upgraded);
    (directory, config, shape)
}

#[test]
fn production_v50_layout_upgrades_to_current_and_converges_with_fresh() {
    let (_directory, _config, shape) =
        upgrade_fixture("client_schema_production_v50.sqlcipher-fixture", 50);
    assert_eq!(shape, fresh_shape());
}

#[test]
fn branch_v50_layout_upgrades_to_current_and_converges_with_fresh() {
    let (_directory, _config, shape) = upgrade_fixture("client_schema_v50.sqlcipher-fixture", 50);
    assert_eq!(shape, fresh_shape());
}

#[test]
fn branch_v51_layout_upgrades_to_current_and_converges_with_fresh() {
    let (_directory, _config, shape) =
        upgrade_fixture("client_schema_branch_v51.sqlcipher-fixture", 51);
    assert_eq!(shape, fresh_shape());
}

#[test]
fn base_v46_layout_upgrades_to_current_and_converges_with_fresh() {
    let (_directory, _config, shape) =
        upgrade_fixture("client_schema_base_v46.sqlcipher-fixture", 46);
    assert_eq!(shape, fresh_shape());
}

#[test]
fn v67_network_projection_is_quarantined_and_converges_with_fresh() {
    let directory = TempDir::new().unwrap();
    let config = config_at(&directory, "v67.db");
    drop(open(&config));
    {
        let connection = raw_connection(&config.database_path);
        // Reconstruct the v67 layout from a fresh database, without altering immutable fixtures.
        connection.execute_batch(
            "DROP TABLE legacy_network_connector_registrations;
             DROP TABLE legacy_network_accounts;
             DROP TABLE legacy_network_conversations;
             DROP TABLE legacy_network_messages;
             DROP TABLE legacy_network_reactions;
             DROP TABLE legacy_network_read_watermarks;
             UPDATE schema_meta SET version=67;
             INSERT INTO network_connector_registrations VALUES('device',1,'[\"net\"]',0,'device');
             INSERT INTO network_messages(message_id,conversation_id,network,account_id,producer_device_id,remote_id,direction,sender_ref,body,sent_at_ms,attachments_json,placeholder,imported,authorized_by_cursor)
             VALUES('message','conversation','net','account','device','remote','incoming','sender','body',1,'[]','',0,1);
             INSERT INTO network_attachment_refs VALUES('message',0,'attachment');
             INSERT INTO network_media_local VALUES('message',0,'prepared');"
        ).unwrap();
        assert_eq!(schema_version(&connection), 67);
    }
    drop(open(&config));
    let upgraded = raw_connection(&config.database_path);
    assert_eq!(schema_version(&upgraded), CURRENT_SCHEMA_VERSION);
    assert_eq!(schema_shape(&upgraded), fresh_shape());
    for (query, expected) in [
        ("SELECT count(*) FROM network_connector_registrations", 0),
        (
            "SELECT count(*) FROM legacy_network_connector_registrations",
            1,
        ),
        ("SELECT count(*) FROM network_messages", 0),
        ("SELECT count(*) FROM legacy_network_messages", 1),
        (
            "SELECT count(*) FROM network_attachment_refs WHERE attachment_id='attachment'",
            2,
        ),
        (
            "SELECT count(*) FROM network_attachment_refs WHERE attachment_id='prepared'",
            1,
        ),
        (
            "SELECT count(*) FROM network_media_local WHERE prepared_attachment_id='prepared'",
            0,
        ),
    ] {
        assert_eq!(
            upgraded
                .query_row(query, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            expected,
            "{query}"
        );
    }
    drop(upgraded);
    drop(open(&config));
    let reopened = raw_connection(&config.database_path);
    assert_eq!(schema_shape(&reopened), fresh_shape());
    assert_eq!(
        reopened
            .query_row("SELECT count(*) FROM legacy_network_messages", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        1
    );
}

#[test]
fn upgraded_database_rejects_the_next_unknown_schema_version() {
    let (_directory, config, _shape) =
        upgrade_fixture("client_schema_branch_v51.sqlcipher-fixture", 51);
    {
        let connection = raw_connection(&config.database_path);
        connection
            .execute(
                "UPDATE schema_meta SET version=?",
                [CURRENT_SCHEMA_VERSION + 1],
            )
            .unwrap();
    }
    assert!(matches!(
        Client::open(config, DatabaseKey::new(&DB_KEY).unwrap()),
        Err(Error::UnsupportedSchema)
    ));
}
