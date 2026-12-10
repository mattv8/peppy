use super::*;
use peppy_crypto::create_vault_check_header;

const DEAD_ROWS: u64 = 5_000;
const LIVE_ROWS: u64 = 3_000;

/// Inserts `count` one-byte rows at cursors 1..=count for `generation`.
fn insert_rows(conn: &Connection, generation: i64, count: u64) {
    conn.execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{count}) \
             INSERT INTO snapshot_records(generation,cursor,wire) SELECT {generation}, i, x'00' FROM n;"
        ))
        .unwrap();
}

/// Detail lines of `EXPLAIN QUERY PLAN` for `sql`, with every parameter bound to a dummy.
fn plan(conn: &Connection, sql: &str) -> Vec<String> {
    let parameters = conn.prepare(sql).unwrap().parameter_count();
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    statement
        .query_map(rusqlite::params_from_iter(vec![1i64; parameters]), |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn snapshot_gc_and_reuse_statements_search_the_primary_key() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("query-plans.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[94; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();

    // Generation 1 becomes dead when generation 2 begins. Generation 2 is the reuse source of
    // the staging generation 3 and stays exempt; generation 1 is ordinary garbage.
    let dead = client
        .begin_snapshot(Cursor(DEAD_ROWS), DEAD_ROWS, SnapshotPurpose::Resync)
        .unwrap();
    insert_rows(
        &client.lock().unwrap().conn,
        dead.generation as i64,
        DEAD_ROWS,
    );
    let source = client
        .begin_snapshot(Cursor(LIVE_ROWS), LIVE_ROWS, SnapshotPurpose::Resync)
        .unwrap();
    insert_rows(
        &client.lock().unwrap().conn,
        source.generation as i64,
        LIVE_ROWS,
    );
    let staging = client
        .begin_snapshot_with_manifest(Cursor(LIVE_ROWS), LIVE_ROWS, None)
        .unwrap();
    insert_rows(
        &client.lock().unwrap().conn,
        staging.generation as i64,
        LIVE_ROWS,
    );

    let guard = client.lock().unwrap();
    let statements = [
        ("dead-generation selection", snapshot_sql::DEAD_GENERATION),
        ("batch COUNT/SUM", snapshot_sql::BATCH_TOTALS),
        ("batch DELETE", snapshot_sql::BATCH_DELETE),
        ("reuse lookup", snapshot_sql::REUSE_LOOKUP),
        ("reuse move", snapshot_sql::REUSE_MOVE),
        ("prefix delete", snapshot_sql::REUSE_PREFIX_DELETE),
        ("journal copy", snapshot_sql::JOURNAL_COPY),
        ("drain delete", snapshot_sql::DRAIN_DELETE),
    ];
    for (name, sql) in statements {
        let steps = plan(&guard.conn, sql);
        eprintln!("{name}: {steps:?}");
        assert!(
            !steps
                .iter()
                .any(|step| step.starts_with("SCAN") && step.contains("snapshot_records")),
            "{name} scans snapshot_records: {steps:?}"
        );
    }
}
