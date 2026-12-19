use std::env;

use sqlx::{Connection, PgConnection};
use uuid::Uuid;

const UP: [&str; 40] = [
    include_str!("../migrations/0001_foundation.sql"),
    include_str!("../migrations/0002_messaging.sql"),
    include_str!("../migrations/0003_pairing_proofs.sql"),
    include_str!("../migrations/0004_device_capabilities.sql"),
    include_str!("../migrations/0005_attachments.sql"),
    include_str!("../migrations/0006_attachment_shares.sql"),
    include_str!("../migrations/0007_snapshot_retention.sql"),
    include_str!("../migrations/0008_storage_hardening.sql"),
    include_str!("../migrations/0009_compaction.sql"),
    include_str!("../migrations/0010_attachment_references.sql"),
    include_str!("../migrations/0011_mobile_gateway.sql"),
    include_str!("../migrations/0012_durable_wake_leases.sql"),
    include_str!("../migrations/0013_pairing_join_requests.sql"),
    include_str!("../migrations/0014_enrollment.sql"),
    include_str!("../migrations/0015_remove_legacy_pairing.sql"),
    include_str!("../migrations/0016_multi_vault.sql"),
    include_str!("../migrations/0017_device_presence.sql"),
    include_str!("../migrations/0018_computer_enrollment.sql"),
    include_str!("../migrations/0019_attachment_retention.sql"),
    include_str!("../migrations/0020_admission.sql"),
    include_str!("../migrations/0021_community_rls.sql"),
    include_str!("../migrations/0022_origin_tags.sql"),
    include_str!("../migrations/0023_origin_tag_indexes.sql"),
    include_str!("../migrations/0024_compacted_origin_tag_index.sql"),
    include_str!("../migrations/0025_validate_origin_tag_constraints.sql"),
    include_str!("../migrations/0026_draft_retention.sql"),
    include_str!("../migrations/0027_mcp.sql"),
    include_str!("../migrations/0028_mcp_oauth.sql"),
    include_str!("../migrations/0029_mcp_cleanup_jobs.sql"),
    include_str!("../migrations/0030_live_ticket_sessions.sql"),
    include_str!("../migrations/0031_membership_versions.sql"),
    include_str!("../migrations/0032_live_ticket_cleanup_indexes.sql"),
    include_str!("../migrations/0033_live_ticket_admission_events.sql"),
    include_str!("../migrations/0034_vault_identity.sql"),
    include_str!("../migrations/0035_device_cursor_reports.sql"),
    include_str!("../migrations/0036_mcp_grant_fence.sql"),
    include_str!("../migrations/0037_mcp_oauth_provisional.sql"),
    include_str!("../migrations/0038_connectors.sql"),
    include_str!("../migrations/0039_publisher_pin_retention.sql"),
    include_str!("../migrations/0040_sync_performance_indexes.sql"),
];

const DOWN: [&str; 40] = [
    include_str!("../migrations/down/0001_foundation.down.sql"),
    include_str!("../migrations/down/0002_messaging.down.sql"),
    include_str!("../migrations/down/0003_pairing_proofs.down.sql"),
    include_str!("../migrations/down/0004_device_capabilities.down.sql"),
    include_str!("../migrations/down/0005_attachments.down.sql"),
    include_str!("../migrations/down/0006_attachment_shares.down.sql"),
    include_str!("../migrations/down/0007_snapshot_retention.down.sql"),
    include_str!("../migrations/down/0008_storage_hardening.down.sql"),
    include_str!("../migrations/down/0009_compaction.down.sql"),
    include_str!("../migrations/down/0010_attachment_references.down.sql"),
    include_str!("../migrations/down/0011_mobile_gateway.down.sql"),
    include_str!("../migrations/down/0012_durable_wake_leases.down.sql"),
    include_str!("../migrations/down/0013_pairing_join_requests.down.sql"),
    include_str!("../migrations/down/0014_enrollment.down.sql"),
    include_str!("../migrations/down/0015_remove_legacy_pairing.down.sql"),
    include_str!("../migrations/down/0016_multi_vault.down.sql"),
    include_str!("../migrations/down/0017_device_presence.down.sql"),
    include_str!("../migrations/down/0018_computer_enrollment.down.sql"),
    include_str!("../migrations/down/0019_attachment_retention.down.sql"),
    include_str!("../migrations/down/0020_admission.down.sql"),
    include_str!("../migrations/down/0021_community_rls.down.sql"),
    include_str!("../migrations/down/0022_origin_tags.down.sql"),
    include_str!("../migrations/down/0023_origin_tag_indexes.down.sql"),
    include_str!("../migrations/down/0024_compacted_origin_tag_index.down.sql"),
    include_str!("../migrations/down/0025_validate_origin_tag_constraints.down.sql"),
    include_str!("../migrations/down/0026_draft_retention.down.sql"),
    include_str!("../migrations/down/0027_mcp.down.sql"),
    include_str!("../migrations/down/0028_mcp_oauth.down.sql"),
    include_str!("../migrations/down/0029_mcp_cleanup_jobs.down.sql"),
    include_str!("../migrations/down/0030_live_ticket_sessions.down.sql"),
    include_str!("../migrations/down/0031_membership_versions.down.sql"),
    include_str!("../migrations/down/0032_live_ticket_cleanup_indexes.down.sql"),
    include_str!("../migrations/down/0033_live_ticket_admission_events.down.sql"),
    include_str!("../migrations/down/0034_vault_identity.down.sql"),
    include_str!("../migrations/down/0035_device_cursor_reports.down.sql"),
    include_str!("../migrations/down/0036_mcp_grant_fence.down.sql"),
    include_str!("../migrations/down/0037_mcp_oauth_provisional.down.sql"),
    include_str!("../migrations/down/0038_connectors.down.sql"),
    include_str!("../migrations/down/0039_publisher_pin_retention.down.sql"),
    include_str!("../migrations/down/0040_sync_performance_indexes.down.sql"),
];

#[tokio::test]
async fn migrations_round_trip_in_an_isolated_schema() {
    let database_url = env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL is required; integration tests never silently skip");
    let schema = format!("migration_round_trip_{}", Uuid::new_v4().simple());
    let mut database = PgConnection::connect(&database_url).await.unwrap();
    let quoted_schema = quote_identifier(&schema);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA {quoted_schema}"
    )))
    .execute(&mut database)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SET search_path TO {quoted_schema}"
    )))
    .execute(&mut database)
    .await
    .unwrap();

    for (version, migration) in UP.iter().enumerate() {
        let predecessor = schema_fingerprint(&mut database, &schema).await;
        run(&mut database, migration).await;
        seed_populated_downgrade_case(&mut database, version).await;
        run(&mut database, DOWN[version]).await;
        assert_populated_downgrade_case(&mut database, version).await;
        assert_eq!(
            schema_fingerprint(&mut database, &schema).await,
            predecessor
        );
        run(&mut database, UP[version]).await;
    }
    assert_latest_schema(&mut database).await;
    let latest_schema = schema_fingerprint(&mut database, &schema).await;

    run(&mut database, "BEGIN").await;
    run(&mut database, "INSERT INTO attachment_removals(vault_id,attachment_id,object_key,ciphertext_bytes) VALUES ('00000000-0000-0000-0000-000000000020','00000000-0000-0000-0000-000000000099','private/unsafe',1)").await;
    assert!(run_result(&mut database, DOWN[18]).await.is_err());
    run(&mut database, "ROLLBACK").await;
    assert_eq!(
        schema_fingerprint(&mut database, &schema).await,
        latest_schema
    );

    run(&mut database, "BEGIN").await;
    for migration in DOWN.iter().rev() {
        run(&mut database, migration).await;
    }
    assert_eq!(schema_fingerprint(&mut database, &schema).await, "");
    run(&mut database, "ROLLBACK").await;
    assert_eq!(
        schema_fingerprint(&mut database, &schema).await,
        latest_schema
    );

    run(&mut database, "BEGIN").await;
    assert!(run_result(&mut database, DOWN[6]).await.is_err());
    run(&mut database, "ROLLBACK").await;
    assert_eq!(
        schema_fingerprint(&mut database, &schema).await,
        latest_schema
    );

    assert_populated_draft_downgrade_refused(&mut database, &schema, &latest_schema).await;
    assert_connector_downgrade_safety(&mut database, &schema, &latest_schema).await;

    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {quoted_schema} CASCADE"
    )))
    .execute(&mut database)
    .await
    .unwrap();
}

const DRAFT_BASE_SEED: &str = "
    INSERT INTO vaults(vault_id, public_key_profile, encrypted_vault_check_header, key_epoch, profile_fingerprint)
    VALUES ('00000000-0000-0000-0000-000000000030', '{}', '\\x01', 1, repeat('d', 64)) ON CONFLICT (vault_id) DO NOTHING;
    INSERT INTO devices(vault_id, device_id, role, public_key, profile_fingerprint, key_epoch)
    VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', 'device', '{}', repeat('d', 64), 1);
";

async fn assert_connector_downgrade_safety(
    database: &mut PgConnection,
    schema: &str,
    latest_schema: &str,
) {
    let cases = [
        (
            "active device",
            "INSERT INTO connector_devices(vault_id, device_id, networks) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '{}')",
        ),
        (
            "device cleanup",
            "UPDATE devices SET revoked_at = now() WHERE device_id = '00000000-0000-0000-0000-000000000031'; INSERT INTO connector_devices(vault_id, device_id, networks, cleanup_pending) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '{}', true)",
        ),
        (
            "prepared",
            "INSERT INTO connector_operations(id, vault_id, owner_device_id, worker_device_id, state) VALUES ('00000000-0000-0000-0000-000000000032', '00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '00000000-0000-0000-0000-000000000031', 'prepared')",
        ),
        (
            "activated",
            "INSERT INTO connector_operations(id, vault_id, owner_device_id, worker_device_id, state) VALUES ('00000000-0000-0000-0000-000000000032', '00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '00000000-0000-0000-0000-000000000031', 'activated')",
        ),
        (
            "operation cleanup",
            "INSERT INTO connector_operations(id, vault_id, owner_device_id, worker_device_id, state, cleanup_pending) VALUES ('00000000-0000-0000-0000-000000000032', '00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '00000000-0000-0000-0000-000000000031', 'revoked', true)",
        ),
        (
            "cleanup job",
            "INSERT INTO connector_cleanup_jobs(vault_id, worker_device_id, revoke_device) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', true)",
        ),
    ];
    for (source, seed) in cases {
        run(database, "BEGIN").await;
        run(database, DRAFT_BASE_SEED).await;
        run(database, seed).await;
        let error = run_result(database, DOWN[37])
            .await
            .expect_err(source)
            .to_string();
        assert!(
            error.contains("active state or cleanup work"),
            "{source}: {error}"
        );
        run(database, "ROLLBACK").await;
        assert_eq!(
            schema_fingerprint(database, schema).await,
            latest_schema,
            "{source}"
        );
    }
    run(database, "BEGIN").await;
    run(database, DRAFT_BASE_SEED).await;
    run(database, "UPDATE devices SET revoked_at = now() WHERE device_id = '00000000-0000-0000-0000-000000000031'; INSERT INTO connector_devices(vault_id, device_id, networks) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '{}'); INSERT INTO connector_operations(id, vault_id, owner_device_id, worker_device_id, state) VALUES ('00000000-0000-0000-0000-000000000032', '00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000031', '00000000-0000-0000-0000-000000000031', 'completed')").await;
    run(database, DOWN[37]).await;
    run(database, "ROLLBACK").await;
    assert_eq!(schema_fingerprint(database, schema).await, latest_schema);
}

/// Each populated draft source must refuse the 0026 downgrade and leave the schema unchanged.
async fn assert_populated_draft_downgrade_refused(
    database: &mut PgConnection,
    schema: &str,
    latest_schema: &str,
) {
    let cases: [(&str, &str); 6] = [
        (
            "draft_incarnations",
            "INSERT INTO draft_incarnations(vault_id, draft_id) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000033')",
        ),
        (
            "draft_branches",
            "INSERT INTO draft_branches(vault_id, draft_id, branch_id, head_revision_id, state, expires_at, change_seq) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000033', '00000000-0000-0000-0000-000000000034', '00000000-0000-0000-0000-000000000035', 'live', now() + interval '1 day', 1)",
        ),
        (
            "draft_terminals",
            "INSERT INTO draft_terminals(vault_id, draft_id, reason, change_seq) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000033', 'discarded', 1)",
        ),
        (
            "attachments.draft_id",
            "INSERT INTO attachments(vault_id, attachment_id, object_key, ciphertext_bytes, ciphertext_sha256, created_by_device_id, draft_id) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000036', 'draft-attachment', 1, decode(repeat('01', 32), 'hex'), '00000000-0000-0000-0000-000000000031', '00000000-0000-0000-0000-000000000033')",
        ),
        (
            "upload_reservations.draft_id",
            "INSERT INTO upload_reservations(vault_id, attachment_id, device_id, object_key, declared_bytes, declared_sha256, draft_id) VALUES ('00000000-0000-0000-0000-000000000030', '00000000-0000-0000-0000-000000000037', '00000000-0000-0000-0000-000000000031', 'draft-reservation', 1, decode(repeat('02', 32), 'hex'), '00000000-0000-0000-0000-000000000033')",
        ),
        (
            "draft_expired deletions",
            "INSERT INTO storage_deletions(object_key, vault_id, reason) VALUES ('draft-expired', '00000000-0000-0000-0000-000000000030', 'draft_expired')",
        ),
    ];
    for (source, seed) in cases {
        run(database, "BEGIN").await;
        run(database, DRAFT_BASE_SEED).await;
        run(database, seed).await;
        let error = run_result(database, DOWN[25])
            .await
            .expect_err(source)
            .to_string();
        assert!(
            error.contains("draft data is present"),
            "{source}: unexpected refusal: {error}"
        );
        run(database, "ROLLBACK").await;
        assert_eq!(
            schema_fingerprint(database, schema).await,
            latest_schema,
            "{source}: refused downgrade must leave the schema unchanged"
        );
    }
}

async fn assert_populated_downgrade_case(database: &mut PgConnection, version: usize) {
    if version != 15 {
        return;
    }
    let admin: (Uuid, String, Vec<u8>) =
        sqlx::query_as("SELECT vault_id, password_hash, request_digest FROM instance_admin")
            .fetch_one(&mut *database)
            .await
            .unwrap();
    assert_eq!(admin.0, Uuid::from_u128(0x20));
    assert_eq!(admin.1, "hash");
    assert_eq!(admin.2, vec![1; 32]);
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_sessions")
        .fetch_one(&mut *database)
        .await
        .unwrap();
    assert_eq!(sessions, 0, "0016 invalidates old vault-bound sessions");
}

async fn run(database: &mut PgConnection, migration: &str) {
    run_result(database, migration).await.unwrap();
}

async fn assert_latest_schema(database: &mut PgConnection) {
    assert!(column_exists(database, "device_cursors", "reported_at").await);
    assert!(!table_exists(database, "pairing_challenges").await);
    assert!(!table_exists(database, "pairing_intents").await);
    assert!(!table_exists(database, "pairing_join_requests").await);
    assert!(table_exists(database, "vault_owners").await);
    assert!(table_exists(database, "vault_invites").await);
    assert!(table_exists(database, "vault_requests").await);
    assert!(table_exists(database, "device_admissions").await);
    assert!(table_exists(database, "phone_invitations").await);
    assert!(table_exists(database, "computer_enrollments").await);
    assert!(table_exists(database, "device_presence").await);
    assert!(table_exists(database, "device_sockets").await);
    assert!(table_exists(database, "attachment_retention_uses").await);
    assert!(table_exists(database, "attachment_retention_devices").await);
    assert!(table_exists(database, "attachment_removals").await);
    assert!(column_exists(database, "attachment_removals", "policy_version").await);
    assert!(index_exists(database, "device_sockets_active_by_device").await);
    assert!(index_exists(database, "device_sockets_responsive_by_device").await);
    assert!(index_exists(database, "device_wake_jobs_lease_due").await);
    assert!(constraint_exists(database, "storage_deletions_reason_check").await);
    assert!(function_exists(database, "peppy_reject_mutation").await);
    assert!(trigger_exists(database, "encrypted_records_immutable").await);
    assert!(column_exists(database, "encrypted_records", "origin_tag").await);
    assert!(column_exists(database, "compacted_records", "origin_tag").await);
    assert!(table_exists(database, "draft_incarnations").await);
    assert!(table_exists(database, "draft_branches").await);
    assert!(table_exists(database, "draft_revisions").await);
    assert!(table_exists(database, "draft_terminals").await);
    assert!(table_exists(database, "draft_attachment_holds").await);
    assert!(column_exists(database, "vaults", "draft_change_seq").await);
    assert!(column_exists(database, "attachments", "draft_id").await);
    assert!(index_exists(database, "draft_terminals_change_seq").await);
    assert!(index_exists(database, "encrypted_records_origin_tag_unique").await);
    assert!(index_exists(database, "compacted_records_origin_tag_unique").await);
    assert!(table_exists(database, "connector_devices").await);
    assert!(table_exists(database, "connector_operations").await);
    assert!(index_exists(database, "connector_operations_live_owner_idx").await);
    assert!(table_exists(database, "connector_cleanup_jobs").await);
    assert!(table_exists(database, "membership_versions").await);
    assert!(function_exists(database, "membership_version_invalidate").await);
    assert!(index_exists(database, "live_tickets_expiry_reap_idx").await);
    assert!(index_exists(database, "live_tickets_consumed_reap_idx").await);
    assert!(index_exists(database, "live_ticket_sessions_tombstone_reap_idx").await);
    assert!(table_exists(database, "live_ticket_admission_events").await);
    assert!(
        index_exists(
            database,
            "live_ticket_admission_events_device_kind_created_idx"
        )
        .await
    );
    assert!(index_exists(database, "live_ticket_admission_events_created_at_idx").await);
    assert!(index_exists(database, "compacted_records_command_idx").await);
    assert!(column_exists(database, "encrypted_records", "wire_flags").await);
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM membership_versions WHERE vault_id = '00000000-0000-0000-0000-000000000030'",
    )
    .fetch_one(&mut *database)
    .await
    .unwrap();
    assert_eq!(
        version, 1,
        "backfill creates protocol-valid membership tokens"
    );
}

async fn seed_populated_downgrade_case(database: &mut PgConnection, version: usize) {
    match version {
        6 => {
            sqlx::query(
                "INSERT INTO outbox_jobs(vault_id, cursor, kind, payload) VALUES ('00000000-0000-0000-0000-000000000001', 1, 'legacy', NULL)",
            )
            .execute(&mut *database)
            .await
            .unwrap();
        }
        8 => {
            run(
                database,
                "
                INSERT INTO vaults(vault_id, public_key_profile, encrypted_vault_check_header, key_epoch, profile_fingerprint)
                VALUES ('00000000-0000-0000-0000-000000000010', '{}', '\\x01', 1, repeat('a', 64));
                INSERT INTO devices(vault_id, device_id, role, public_key, profile_fingerprint, key_epoch)
                VALUES ('00000000-0000-0000-0000-000000000010', '00000000-0000-0000-0000-000000000011', 'device', '{}', repeat('a', 64), 1);
                INSERT INTO attachments(vault_id, attachment_id, object_key, ciphertext_bytes, ciphertext_sha256, created_by_device_id)
                VALUES ('00000000-0000-0000-0000-000000000010', '00000000-0000-0000-0000-000000000012', 'private', 1, decode(repeat('01', 32), 'hex'), '00000000-0000-0000-0000-000000000011');
                INSERT INTO public_attachment_copies(share_id, vault_id, attachment_id, object_key, token_digest, safe_name, media_type, byte_count, created_by_device_id)
                VALUES ('00000000-0000-0000-0000-000000000013', '00000000-0000-0000-0000-000000000010', '00000000-0000-0000-0000-000000000012', 'public', decode(repeat('02', 32), 'hex'), 'file', 'text/plain', 1, '00000000-0000-0000-0000-000000000011');
                DELETE FROM attachments WHERE attachment_id = '00000000-0000-0000-0000-000000000012';
                INSERT INTO storage_deletions(object_key, vault_id, reason)
                VALUES ('private', '00000000-0000-0000-0000-000000000010', 'finalized_attachment');
                ",
            )
            .await;
        }
        10 => {
            sqlx::query(
                "INSERT INTO storage_deletions(object_key, vault_id, reason) VALUES ('deleted-vault', '00000000-0000-0000-0000-000000000010', 'vault_deleted')",
            )
            .execute(&mut *database)
            .await
            .unwrap();
        }
        15 => {
            run(database, "
                INSERT INTO vaults(vault_id, public_key_profile, encrypted_vault_check_header, key_epoch, profile_fingerprint)
                VALUES ('00000000-0000-0000-0000-000000000020', '{}', '\\x01', 1, repeat('b', 64)),
                       ('00000000-0000-0000-0000-000000000021', '{}', '\\x01', 1, repeat('c', 64));
                INSERT INTO vault_owners(vault_id, username, password_hash, is_admin, operation_id, request_digest)
                VALUES ('00000000-0000-0000-0000-000000000020', 'admin', 'hash', TRUE, '00000000-0000-0000-0000-000000000022', decode(repeat('01', 32), 'hex')),
                       ('00000000-0000-0000-0000-000000000021', 'owner', 'hash', FALSE, '00000000-0000-0000-0000-000000000023', decode(repeat('02', 32), 'hex'));
                INSERT INTO instance_sessions(token_digest, vault_id, expires_at) VALUES (decode(repeat('03', 32), 'hex'), '00000000-0000-0000-0000-000000000020', now() + interval '1 hour');
                INSERT INTO vault_invites(id, token_digest, created_by, state, expires_at) VALUES ('00000000-0000-0000-0000-000000000024', decode(repeat('04', 32), 'hex'), '00000000-0000-0000-0000-000000000020', 'used', now() + interval '1 hour');
                INSERT INTO vault_requests(id, invite_id, display_name, client_kind, secret_digest, state, expires_at) VALUES ('00000000-0000-0000-0000-000000000025', '00000000-0000-0000-0000-000000000024', 'requester', 'desktop', decode(repeat('05', 32), 'hex'), 'pending', now() + interval '1 hour');
            ").await;
        }
        29 => {
            run(database, "
                INSERT INTO vaults(vault_id, public_key_profile, encrypted_vault_check_header, key_epoch, profile_fingerprint)
                VALUES ('00000000-0000-0000-0000-000000000030', '{}', '\\x01', 1, repeat('d', 64));
            ")
            .await;
        }
        _ => {}
    }
}

async fn schema_fingerprint(database: &mut PgConnection, schema: &str) -> String {
    let fingerprint: String = sqlx::query_scalar(
        "
        SELECT coalesce(string_agg(definition, E'\\n' ORDER BY definition), '')
        FROM (
          SELECT 'column|' || c.relname || '|' || a.attname || '|' || pg_catalog.format_type(a.atttypid, a.atttypmod) || '|' || a.attnotnull::text || '|' || coalesce(pg_get_expr(d.adbin, d.adrelid), '') AS definition
          FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
          WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped
          UNION ALL
          SELECT 'constraint|' || c.relname || '|' || con.conname || '|' || pg_get_constraintdef(con.oid, true)
          FROM pg_constraint con JOIN pg_class c ON c.oid = con.conrelid WHERE con.connamespace = current_schema()::regnamespace
          UNION ALL
          SELECT 'index|' || pg_get_indexdef(i.indexrelid)
          FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relnamespace = current_schema()::regnamespace
          UNION ALL
          SELECT 'function|' || p.proname || '|' || pg_get_functiondef(p.oid)
          FROM pg_proc p WHERE p.pronamespace = current_schema()::regnamespace
          UNION ALL
          SELECT 'trigger|' || c.relname || '|' || pg_get_triggerdef(t.oid, true)
          FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid
          WHERE c.relnamespace = current_schema()::regnamespace AND NOT t.tgisinternal
        ) catalog",
    )
    .fetch_one(&mut *database)
    .await
    .unwrap();
    fingerprint.replace(schema, "<schema>")
}

async fn run_result(database: &mut PgConnection, migration: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(migration.to_owned()))
        .execute(database)
        .await
        .map(|_| ())
}

async fn table_exists(database: &mut PgConnection, table: &str) -> bool {
    relation_exists(database, "r", table).await
}

async fn index_exists(database: &mut PgConnection, index: &str) -> bool {
    relation_exists(database, "i", index).await
}

async fn relation_exists(database: &mut PgConnection, kind: &str, name: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_class WHERE relnamespace = current_schema()::regnamespace AND relkind::text = $1 AND relname = $2)",
    )
    .bind(kind)
    .bind(name)
    .fetch_one(database)
    .await
    .unwrap()
}

async fn column_exists(database: &mut PgConnection, table: &str, column: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name=$1 AND column_name=$2)")
        .bind(table)
        .bind(column)
        .fetch_one(database)
        .await
        .unwrap()
}

async fn constraint_exists(database: &mut PgConnection, constraint: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_constraint WHERE connamespace = current_schema()::regnamespace AND conname = $1)",
    )
    .bind(constraint)
    .fetch_one(database)
    .await
    .unwrap()
}

async fn function_exists(database: &mut PgConnection, function: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_proc WHERE pronamespace = current_schema()::regnamespace AND proname = $1)",
    )
    .bind(function)
    .fetch_one(database)
    .await
    .unwrap()
}

async fn trigger_exists(database: &mut PgConnection, trigger: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = 'encrypted_records'::regclass AND tgname = $1 AND NOT tgisinternal)",
    )
    .bind(trigger)
    .fetch_one(database)
    .await
    .unwrap()
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// Pairing before the upgrade wrote no cursor rows. The 0035 backfill gives every
/// non-revoked device without one a `(0, now())` report, so a device that never
/// reported keeps holding the floor after the upgrade, even when another device has
/// progressed past it. A revoked device gets no row.
#[tokio::test]
async fn device_cursor_backfill_keeps_predating_devices_counting() {
    let database_url = env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL is required; integration tests never silently skip");
    let schema = format!("migration_cursor_backfill_{}", Uuid::new_v4().simple());
    let quoted_schema = quote_identifier(&schema);
    let mut database = PgConnection::connect(&database_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA {quoted_schema}"
    )))
    .execute(&mut database)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SET search_path TO {quoted_schema}"
    )))
    .execute(&mut database)
    .await
    .unwrap();
    for migration in &UP[..34] {
        run(&mut database, migration).await;
    }
    let vault = Uuid::from_u128(0x35_0000_0000_0000_0000_0000_0000_0001);
    let predating = Uuid::from_u128(0x35_0000_0000_0000_0000_0000_0000_0002);
    let revoked = Uuid::from_u128(0x35_0000_0000_0000_0000_0000_0000_0003);
    sqlx::query("INSERT INTO vaults(vault_id, public_key_profile, encrypted_vault_check_header, key_epoch, profile_fingerprint) VALUES($1,'{}','\\x01',1,repeat('e',64))")
        .bind(vault)
        .execute(&mut database)
        .await
        .unwrap();
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,created_at) VALUES($1,$2,'device','{}',repeat('e',64),1,now()-interval '60 days'), ($1,$3,'device','{}',repeat('e',64),1,now()-interval '60 days')")
        .bind(vault)
        .bind(predating)
        .bind(revoked)
        .execute(&mut database)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET revoked_at=now() WHERE vault_id=$1 AND device_id=$2")
        .bind(vault)
        .bind(revoked)
        .execute(&mut database)
        .await
        .unwrap();
    run(&mut database, UP[34]).await;

    let rows: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT device_id, receive_cursor FROM device_cursors WHERE vault_id=$1")
            .bind(vault)
            .fetch_all(&mut database)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![(predating, 0)],
        "only the non-revoked device is backfilled"
    );

    // Another device progressed to cursor 10 after the upgrade. Without the backfill
    // the predating device would not count, and the floor would move to 10.
    let advanced = Uuid::from_u128(0x35_0000_0000_0000_0000_0000_0000_0004);
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch) VALUES($1,$2,'device','{}',repeat('e',64),1)")
        .bind(vault)
        .bind(advanced)
        .execute(&mut database)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_cursors(vault_id,device_id,receive_cursor) VALUES($1,$2,10)")
        .bind(vault)
        .bind(advanced)
        .execute(&mut database)
        .await
        .unwrap();
    sqlx::query("INSERT INTO event_log(vault_id,cursor,envelope_id,producer_device_id,producer_sequence,purpose,cipher_digest,envelope) SELECT $1,n,gen_random_uuid(),$2,n,'event','\\x00','{}' FROM generate_series(1,10) AS n")
        .bind(vault)
        .bind(advanced)
        .execute(&mut database)
        .await
        .unwrap();
    sqlx::query("UPDATE vaults SET next_cursor=10 WHERE vault_id=$1")
        .bind(vault)
        .execute(&mut database)
        .await
        .unwrap();

    let options = {
        let mut url = url::Url::parse(&database_url).unwrap();
        url.query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        url
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(options.as_str())
        .await
        .unwrap();
    let removed =
        peppy_server::api::prune_replay_log(&pool, std::time::Duration::from_secs(30 * 86_400))
            .await
            .unwrap();
    assert_eq!(removed, 0, "the backfilled device holds the floor at 0");
    let floor: i64 = sqlx::query_scalar("SELECT replay_floor_cursor FROM vaults WHERE vault_id=$1")
        .bind(vault)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(floor, 0);
    pool.close().await;

    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {quoted_schema} CASCADE"
    )))
    .execute(&mut database)
    .await
    .unwrap();
}
