use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use peppy_crypto::create_vault_check_header;
use peppy_crypto::enrollment::EnrollmentContext;
use rusqlite::StatementStatus;
use serde_json::json;
use std::time::Instant;
use uuid::Uuid;

#[test]
fn private_payload_variants_all_match_is_known_kind() {
    macro_rules! kinds {
            ($($variant:pat => $tag:literal),+ $(,)?) => {{
                fn tag_for(payload: &PrivatePayload) -> &'static str {
                    match payload {
                        $($variant => $tag,)+
                    }
                }
                fn variant_tag(pattern: &str) -> String {
                    let variant = pattern.split_once("::").unwrap().1.trim_start();
                    let variant = variant.split([' ', '(', '{']).next().unwrap();
                    let mut tag = String::new();
                    for (index, ch) in variant.chars().enumerate() {
                        if ch.is_ascii_uppercase() && index != 0 {
                            tag.push('_');
                        }
                        tag.push(ch.to_ascii_lowercase());
                    }
                    tag
                }
                $(assert_eq!(variant_tag(stringify!($variant)), $tag);)+
                for tag in [$($tag),+] {
                    assert!(is_known_private_payload_kind(tag), "{tag}");
                    // A recognized tag may still lack required fields; an unknown tag cannot.
                    let value = json!({"kind": tag});
                    match serde_json::from_value::<PrivatePayload>(value) {
                        Ok(payload) => {
                            assert_eq!(tag_for(&payload), tag);
                            assert_eq!(serde_json::to_value(payload).unwrap()["kind"], tag);
                        }
                        Err(error) => assert!(!error.to_string().contains("unknown variant"), "{tag}: {error}"),
                    }
                }
                let payload = PrivatePayload::ReactionCapability { supported: true };
                assert_eq!(serde_json::to_value(&payload).unwrap()["kind"], tag_for(&payload));
            }};
        }
    kinds! {
        PrivatePayload::NetworkRecordsCapability(_) => "network_records_capability",
        PrivatePayload::NetworkConnectorRegistered(_) => "network_connector_registered",
        PrivatePayload::NetworkAccountState(_) => "network_account_state",
        PrivatePayload::NetworkConversation(_) => "network_conversation",
        PrivatePayload::NetworkMessage(_) => "network_message",
        PrivatePayload::NetworkMessageUpdate(_) => "network_message_update",
        PrivatePayload::NetworkReactions(_) => "network_reactions",
        PrivatePayload::NetworkReadWatermark(_) => "network_read_watermark",
        PrivatePayload::NetworkSendRequest(_) => "network_send_request",
        PrivatePayload::NetworkSendResult(_) => "network_send_result",
        PrivatePayload::PhoneRulesCapability(_) => "phone_rules_capability",
        PrivatePayload::PhoneRuleSet(_) => "phone_rule_set",
        PrivatePayload::PhoneRuleState(_) => "phone_rule_state",
        PrivatePayload::PhoneRuleMatch(_) => "phone_rule_match",
        PrivatePayload::ConversationGroupMetadata(_) => "conversation_group_metadata",
        PrivatePayload::RcsConversationMetadata(_) => "rcs_conversation_metadata",
        PrivatePayload::RcsMessageReported { .. } => "rcs_message_reported",
        PrivatePayload::RcsMessageStatus { .. } => "rcs_message_status",
        PrivatePayload::RcsLinkStatus(_) => "rcs_link_status",
        PrivatePayload::RcsLinkEligibility(_) => "rcs_link_eligibility",
        PrivatePayload::MmsDeferredPreview { .. } => "mms_deferred_preview",
        PrivatePayload::MmsMediaBinding { .. } => "mms_media_binding",
        PrivatePayload::MmsMediaDemand { .. } => "mms_media_demand",
        PrivatePayload::MmsMediaFailure { .. } => "mms_media_failure",
        PrivatePayload::RcsMediaState { .. } => "rcs_media_state",
        PrivatePayload::RcsMediaDemand { .. } => "rcs_media_demand",
        PrivatePayload::Message(_) => "message",
        PrivatePayload::SendCommand { .. } => "send_command",
        PrivatePayload::MmsMessage { .. } => "mms_message",
        PrivatePayload::SendMmsCommand { .. } => "send_mms_command",
        PrivatePayload::SendStatus { .. } => "send_status",
        PrivatePayload::SendCancellationRequest { .. } => "send_cancellation_request",
        PrivatePayload::SendCancellationResult { .. } => "send_cancellation_result",
        PrivatePayload::SendCancellationCapability { .. } => "send_cancellation_capability",
        PrivatePayload::ReactionRequest { .. } => "reaction_request",
        PrivatePayload::ReactionResult { .. } => "reaction_result",
        PrivatePayload::ReactionCapability { .. } => "reaction_capability",
        PrivatePayload::GroupMemberChangeRequest { .. } => "group_member_change_request",
        PrivatePayload::GroupMemberChangeResult { .. } => "group_member_change_result",
        PrivatePayload::GroupMemberChangeCapability { .. } => "group_member_change_capability",
        PrivatePayload::GroupNameChangeRequest { .. } => "group_name_change_request",
        PrivatePayload::GroupNameChangeResult { .. } => "group_name_change_result",
        PrivatePayload::GroupNameChangeCapability { .. } => "group_name_change_capability",
        PrivatePayload::MessageReactions { .. } => "message_reactions",
        PrivatePayload::ReadState { .. } => "read_state",
        PrivatePayload::NotificationPosted { .. } => "notification_posted",
        PrivatePayload::NotificationRemoved { .. } => "notification_removed",
        PrivatePayload::NotificationDismiss { .. } => "notification_dismiss",
        PrivatePayload::NotificationMarkRead { .. } => "notification_mark_read",
        PrivatePayload::NotificationDismissalStatus { .. } => "notification_dismissal_status",
        PrivatePayload::AppFilter { .. } => "app_filter",
        PrivatePayload::ConversationPin { .. } => "conversation_pin",
        PrivatePayload::ConversationNickname { .. } => "conversation_nickname",
        PrivatePayload::ConversationFolder { .. } => "conversation_folder",
        PrivatePayload::SenderBlocklist { .. } => "sender_blocklist",
        PrivatePayload::SenderUnblockRequest { .. } => "sender_unblock_request",
        PrivatePayload::SenderUnblockResult { .. } => "sender_unblock_result",
        PrivatePayload::ConversationTone { .. } => "conversation_tone",
        PrivatePayload::NotificationPreferences { .. } => "notification_preferences",
        PrivatePayload::MmsOwnAddress { .. } => "mms_own_address",
        PrivatePayload::MessageOriginAlias { .. } => "message_origin_alias",
        PrivatePayload::DeviceHintRegistered { .. } => "device_hint_registered",
        PrivatePayload::DeviceSucceeded { .. } => "device_succeeded",
        PrivatePayload::ContactBookState { .. } => "contact_book_state",
        PrivatePayload::ContactUpserted { .. } => "contact_upserted",
        PrivatePayload::ContactRemoved { .. } => "contact_removed",
        PrivatePayload::ContactBookDeleted { .. } => "contact_book_deleted",
        PrivatePayload::ContactBookDeletedMember { .. } => "contact_book_deleted_member",
        PrivatePayload::ContactEditRequest { .. } => "contact_edit_request",
        PrivatePayload::ContactEditResult { .. } => "contact_edit_result",
        PrivatePayload::ContactScanRequest { .. } => "contact_scan_request",
        PrivatePayload::ContactScanResult { .. } => "contact_scan_result",
        PrivatePayload::MessageHistorySource { .. } => "message_history_source",
        PrivatePayload::MessageHistoryRequest { .. } => "message_history_request",
        PrivatePayload::MessageHistoryResult { .. } => "message_history_result",
        PrivatePayload::MessageHistoryCancel { .. } => "message_history_cancel",
    }
}

#[cfg(unix)]
#[test]
fn database_leaf_alias_uses_the_existing_file_canonical_path() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("database.sqlite");
    std::fs::write(&database, []).unwrap();
    let alias = directory.path().join("database-alias.sqlite");
    symlink(&database, &alias).unwrap();

    assert_eq!(canonical(&database).unwrap(), canonical(&alias).unwrap());
}

#[test]
fn native_rcs_body_bounds_are_utf8_byte_bounds() {
    assert!(require_native_rcs_body(&"é".repeat(2_048)).is_ok());
    assert!(matches!(
        require_native_rcs_body(""),
        Err(Error::InvalidRequest("RCS body out of bounds"))
    ));
    assert!(matches!(
        require_native_rcs_body(&"é".repeat(2_049)),
        Err(Error::InvalidRequest("RCS body out of bounds"))
    ));
}

#[test]
fn pending_attachment_lookup_matches_pending_eligibility_and_uses_command_index() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("pending-lookup.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[93; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let payload = |attachments: usize| {
        serde_json::to_string(&MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: ConversationId::new(),
                source_sequence: SourceSequence(1),
                attachments: (0..attachments)
                    .map(|_| AttachmentReference {
                        attachment_id: AttachmentId::new(),
                        pending: false,
                    })
                    .collect(),
            },
            source_device_id: DeviceId::new(),
            provider_message_id: None,
            sender_address: Some("+15555550100".into()),
            recipients: vec![],
            subject: None,
            body: String::new(),
            transport: Transport::Mms,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        })
        .unwrap()
    };
    let selected = CommandId::new();
    let historical = CommandId::new();
    let attempted = CommandId::new();
    let empty_sim = CommandId::new();
    let stale_epoch = CommandId::new();
    let malformed = CommandId::new();
    {
        let store = client.lock().unwrap();
        let active_epoch = store.active_epoch.unwrap();
        let insert = |id: CommandId,
                      epoch: u32,
                      subscription: &str,
                      payload: String,
                      historical: bool| {
            store.conn.execute(
                    "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,?,?,?,?)",
                    params![id.to_string(), epoch, subscription, payload, historical],
                ).unwrap();
        };
        insert(selected, active_epoch, "sim", payload(2), false);
        insert(historical, active_epoch, "sim", payload(1), true);
        insert(attempted, active_epoch, "sim", payload(1), false);
        insert(empty_sim, active_epoch, "", payload(1), false);
        insert(stale_epoch, active_epoch + 1, "sim", payload(1), false);
        insert(malformed, active_epoch, "sim", "not-json".into(), false);
        for _ in 0..1_000 {
            insert(
                CommandId::new(),
                active_epoch,
                "sim",
                "not-json".into(),
                false,
            );
        }
        store.conn.execute(
                "INSERT INTO attempts(command_id,state,attempted_at_ms) VALUES(?,'attempt_recorded',0)",
                [attempted.to_string()],
            ).unwrap();
        let plan = store.conn.prepare(
                "EXPLAIN QUERY PLAN SELECT l.payload FROM command_ledger l LEFT JOIN attempts a ON a.command_id=l.command_id WHERE l.command_id=? AND a.command_id IS NULL AND l.historical=0 AND l.subscription_id<>'' AND l.key_epoch=?",
            ).unwrap().query_map(params![selected.to_string(), active_epoch], |row| row.get::<_, String>(3)).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(
            plan.iter().any(|detail| detail.contains("command_id=?")),
            "{plan:?}"
        );
    }
    assert_eq!(
        client.pending_command_attachment_count(selected).unwrap(),
        Some(2)
    );
    for id in [
        historical,
        attempted,
        empty_sim,
        stale_epoch,
        CommandId::new(),
    ] {
        assert_eq!(client.pending_command_attachment_count(id).unwrap(), None);
    }
    assert!(matches!(
        client.pending_command_attachment_count(malformed),
        Err(Error::Database)
    ));
    client
        .lock()
        .unwrap()
        .conn
        .execute("INSERT INTO metadata(k,v) VALUES('restore_guard','1')", [])
        .unwrap();
    assert_eq!(
        client.pending_command_attachment_count(selected).unwrap(),
        None
    );
    client
        .lock()
        .unwrap()
        .conn
        .execute("DELETE FROM metadata WHERE k='restore_guard'", [])
        .unwrap();
    client.lock().unwrap().active_epoch = None;
    assert_eq!(
        client.pending_command_attachment_count(selected).unwrap(),
        None
    );
}

fn drop_post_v45_objects(conn: &Connection) {
    conn.execute_batch(
        "DROP TABLE rcs_mapping_proofs;
              DROP TABLE rcs_conversation_mappings;
              DROP TABLE rcs_send_ledger;
              DROP TABLE rcs_link_status_projection;
              DROP TABLE rcs_link_eligibility_projection;
              DROP TABLE rcs_capability_published;
              DROP TABLE rcs_message_status;
              DROP TABLE rcs_lane_ownership;
              DROP TABLE rcs_conversation_metadata;
              DROP TABLE rcs_message_identities;
              DROP TABLE rcs_provider_detectors;
              ALTER TABLE attempts DROP COLUMN finalized_transport;",
    )
    .unwrap();
}

/// Removes the group-merge and duplicate-suppression objects and their seed metadata, so reopening
/// the fixture runs the real upgrade path instead of finding those objects already present.
fn drop_group_merge_and_suppression_objects(conn: &Connection) {
    const DROPPED_TRIGGER_FILTER: &str = "(name LIKE 'conversation_unmerge_dirty_group_%' OR name LIKE 'conversation_group_message_rosters_%' OR name LIKE 'conversation_group_roster_%' OR name LIKE 'conversation_group_target_roster_%' OR name LIKE 'suppressed_duplicate_messages_%' OR name LIKE 'duplicate_suppression_%')";
    let triggers: Vec<String> = {
        let mut query = conn
            .prepare(&format!(
                "SELECT name FROM sqlite_master WHERE type='trigger' AND {DROPPED_TRIGGER_FILTER}"
            ))
            .unwrap();
        query
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    for trigger in triggers {
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS \"{trigger}\";"))
            .unwrap();
    }
    // HEAD's meta search triggers share the `conversation_group_` prefix and must survive.
    let search_triggers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE 'conversation_group_meta_search_%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(search_triggers, 3);
    let remaining_dropped: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND {DROPPED_TRIGGER_FILTER}"),
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining_dropped, 0);
    for table in [
        "conversation_group_message_rosters",
        "conversation_group_rosters",
        "conversation_group_target_rosters",
        "conversation_group_target_roster_dirty",
        "conversation_merge_kinds",
        "conversation_merge_job_kinds",
        "conversation_merge_moved_threads",
        "suppressed_duplicate_messages",
        "duplicate_suppression_dirty",
    ] {
        conn.execute_batch(&format!("DROP TABLE IF EXISTS {table};"))
            .unwrap();
    }
    conn.execute(
        "DELETE FROM metadata WHERE k IN ('conversation_group_rosters_v1','conversation_group_roster_backfill_done','conversation_group_roster_cursor','conversation_group_roster_generation','duplicate_suppression_v1')",
        [],
    )
    .unwrap();
}

fn schema_shape(conn: &Connection) -> Vec<(String, Vec<String>)> {
    let mut tables = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
    tables
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|table| {
            let table = table.unwrap();
            let mut columns = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap();
            let columns = columns
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (table, columns)
        })
        .collect()
}

fn downgrade_union_fixture(conn: &Connection, version: i64, drop_rcs: bool, drop_drafts: bool) {
    conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
    if drop_rcs {
        drop_post_v45_objects(conn);
    }
    if drop_drafts {
        for table in [
            "draft_sync_conflicts",
            "draft_sync_terminals",
            "draft_send_intents",
            "draft_sync_revisions",
            "draft_media_references",
            "draft_sync_resurrections",
            "draft_sync_resurrection_attachments",
            "draft_attachment_failures",
            "draft_sync_meta",
            "draft_sync_merge_bases",
            "draft_sync_merge_fallbacks",
            "draft_push_attempts",
            "draft_sync_quarantines",
            "draft_sync",
            "attachment_cleanup_intents",
        ] {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS {table};"))
                .unwrap();
        }
    }
    drop_group_merge_and_suppression_objects(conn);
    conn.execute_batch("DROP TABLE IF EXISTS vault_identity_state;")
        .unwrap();
    conn.execute("UPDATE schema_meta SET version=?", [version])
        .unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
}

#[test]
fn production_feature_and_base_layouts_converge_to_current_schema() {
    let directory = tempfile::TempDir::new().unwrap();
    let mut shapes = Vec::new();
    for (name, version, drop_rcs, drop_drafts) in [
        ("fresh", SCHEMA_VERSION, false, false),
        ("production-50", 50, true, false),
        ("branch-51", 51, false, true),
        ("base-46", 46, true, true),
    ] {
        let config = ClientConfig {
            database_path: directory.path().join(format!("{name}.db")),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        };
        let key = || DatabaseKey::new(&[52; 32]).unwrap();
        let client = Client::open(config.clone(), key()).unwrap();
        if name != "fresh" {
            let store = client.lock().unwrap();
            downgrade_union_fixture(&store.conn, version, drop_rcs, drop_drafts);
        }
        drop(client);
        let reopened = Client::open(config, key()).unwrap();
        let store = reopened.lock().unwrap();
        let upgraded_version: i64 = store
            .conn
            .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
            .unwrap();
        assert_eq!(upgraded_version, SCHEMA_VERSION, "{name}");
        shapes.push((name, schema_shape(&store.conn)));
    }
    for (name, shape) in &shapes[1..] {
        assert_eq!(shape, &shapes[0].1, "{name} did not converge");
    }
}

#[test]
fn version_52_upgrade_adds_group_tables_without_changing_mms_thread_rows() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("schema-53.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[53; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    let conversation_id = ConversationId::new().to_string();
    {
        let store = client.lock().unwrap();
        store.conn.execute(
                "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)",
                params!["phone", "generation", "subscription", "thread", conversation_id],
            ).unwrap();
        store
            .conn
            .execute("UPDATE schema_meta SET version=52", [])
            .unwrap();
    }
    drop(client);

    let upgraded = Client::open(config, key()).unwrap();
    let store = upgraded.lock().unwrap();
    for table in [
        "conversation_group_meta",
        "conversation_group_members",
        "rcs_group_mapping",
        "rcs_group_participants",
        "rcs_group_create_ledger",
        "rcs_group_create_terminal",
        "conversation_group_notices",
    ] {
        assert!(table_exists(&store.conn, table).unwrap(), "{table}");
    }
    let preserved: String = store.conn.query_row(
            "SELECT conversation_id FROM mms_thread_conversations WHERE source_device_id='phone' AND provider_thread_id='thread'",
            [],
            |row| row.get(0),
        ).unwrap();
    assert_eq!(preserved, conversation_id);
}

const RCS_MEDIA_TABLES: [&str; 8] = [
    "rcs_media_send_ledger",
    "rcs_google_media_refs",
    "rcs_media_receive",
    "rcs_media_retry_demand",
    "rcs_media_tmp_dedup",
    "rcs_media_send_status",
    "pending_rcs_media_states",
    "rcs_media_state_clocks",
];

const EXPECTED_RCS_MEDIA_SEND_STATUS_57: &str = "CREATE TABLE rcs_media_send_status(
 message_id TEXT NOT NULL,
 attachment_index INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('sending','sent','not_sent','outcome_unknown','members_changed')),
 reason TEXT CHECK(reason IS NULL OR reason IN ('not_allowed_mime','too_large','rejected','failed')),
 CHECK((state='not_sent') = (reason IS NOT NULL)),
 PRIMARY KEY(message_id,attachment_index)
)";
const EXPECTED_RCS_MEDIA_SEND_STATUS_60: &str = "CREATE TABLE \"rcs_media_send_status\"(
 message_id TEXT NOT NULL,
 attachment_index INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('sending','sent','not_sent','outcome_unknown','members_changed','send_failed')),
 reason TEXT CHECK(reason IS NULL OR reason IN ('not_allowed_mime','too_large','rejected','failed')),
 CHECK((state='not_sent') = (reason IS NOT NULL)),
 PRIMARY KEY(message_id,attachment_index)
)";

fn rcs_media_send_status_sql(conn: &Connection) -> String {
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='rcs_media_send_status'",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

fn install_frozen_schema_57_send_status(conn: &Connection) {
    conn.execute_batch("DROP TABLE rcs_media_send_status;")
        .unwrap();
    conn.execute_batch(EXPECTED_RCS_MEDIA_SEND_STATUS_57)
        .unwrap();
}

#[test]
fn version_53_upgrade_adds_rcs_media_tables_without_changing_existing_rows() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("schema-54.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[54; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    let conversation_id = ConversationId::new().to_string();
    {
        let store = client.lock().unwrap();
        store.conn.execute(
                "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)",
                params!["phone", "generation", "subscription", "thread", conversation_id],
            ).unwrap();
        // A schema-53 file has none of the media tables; reproduce that exactly.
        for table in RCS_MEDIA_TABLES {
            store
                .conn
                .execute_batch(&format!("DROP TABLE IF EXISTS {table};"))
                .unwrap();
        }
        store
            .conn
            .execute("UPDATE schema_meta SET version=53", [])
            .unwrap();
    }
    drop(client);

    let upgraded = Client::open(config, key()).unwrap();
    let store = upgraded.lock().unwrap();
    let version: i64 = store
        .conn
        .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    for table in RCS_MEDIA_TABLES {
        assert!(table_exists(&store.conn, table).unwrap(), "{table}");
    }
    let preserved: String = store.conn.query_row(
            "SELECT conversation_id FROM mms_thread_conversations WHERE source_device_id='phone' AND provider_thread_id='thread'",
            [],
            |row| row.get(0),
        ).unwrap();
    assert_eq!(preserved, conversation_id);
}

#[test]
fn late_failed_media_members_changed_publishes_only_new_sibling_checkpoint() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let gateway_id = DeviceId::new();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("late-failed-media-callback.db"),
            vault_id,
            device_id: gateway_id,
        },
        DatabaseKey::new(&[59; 32]).unwrap(),
    )
    .unwrap();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("late callback passphrase", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    client
        .unlock(&profile, &header, "late callback passphrase")
        .unwrap();

    let command_id = CommandId::new();
    let message_id = MessageId::new();
    let conversation_id = ConversationId::new();
    let message = MessagePayload {
        reply_to: None,
        record: MessageRecord {
            message_id,
            conversation_id,
            source_sequence: SourceSequence(1),
            attachments: vec![
                AttachmentReference {
                    attachment_id: AttachmentId::new(),
                    pending: false,
                },
                AttachmentReference {
                    attachment_id: AttachmentId::new(),
                    pending: false,
                },
            ],
        },
        source_device_id: DeviceId::new(),
        provider_message_id: None,
        sender_address: None,
        recipients: vec!["+15555550100".into()],
        subject: None,
        body: String::new(),
        transport: Transport::Rcs,
        direction: Direction::Outgoing,
        rcs_capture: false,
        imported: false,
        sent_at_ms: None,
        ordered_at_ms: None,
        mms_context: None,
    };
    let before = {
        let store = client.lock().unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                    params![
                        message_id.to_string(),
                        conversation_id.to_string(),
                        message.source_device_id.to_string(),
                        1_i64,
                        json(&message).unwrap(),
                    ],
                )
                .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO commands(command_id,message_id,gateway_device_id) VALUES(?,?,?)",
                params![
                    command_id.to_string(),
                    message_id.to_string(),
                    gateway_id.to_string(),
                ],
            )
            .unwrap();
        for (index, attachment, state) in [
            (
                0_i64,
                message.record.attachments[0].attachment_id,
                "outcome_unknown",
            ),
            (
                1_i64,
                message.record.attachments[1].attachment_id,
                "pending",
            ),
        ] {
            store
                    .conn
                    .execute(
                        "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state) VALUES(?,?,?,?)",
                        params![
                            command_id.to_string(),
                            index,
                            attachment.to_string(),
                            state,
                        ],
                    )
                    .unwrap();
        }
        store
                .conn
                .execute(
                    "INSERT INTO rcs_media_send_status(message_id,attachment_index,state,reason) VALUES(?,0,'send_failed',NULL)",
                    [message_id.to_string()],
                )
                .unwrap();
        store
            .conn
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };

    client
        .record_rcs_media_outcome(command_id, 0, "members_changed")
        .unwrap();

    let store = client.lock().unwrap();
    let after = store
        .conn
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(
        after,
        before + 1,
        "only the newly refused sibling is published"
    );
    let states = store
            .conn
            .prepare(
                "SELECT attachment_index,state FROM rcs_media_send_status WHERE message_id=? ORDER BY attachment_index",
            )
            .unwrap()
            .query_map([message_id.to_string()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
    assert_eq!(
        states,
        vec![(0, "send_failed".into()), (1, "members_changed".into())]
    );
}

#[test]
fn schema_60_fresh_database_enforces_send_status_contract() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("fresh-schema-60.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[60; 32]).unwrap(),
    )
    .unwrap();
    let store = client.lock().unwrap();

    assert_eq!(
        rcs_media_send_status_sql(&store.conn),
        EXPECTED_RCS_MEDIA_SEND_STATUS_60
    );
    store
        .conn
        .execute(
            "INSERT INTO rcs_media_send_status VALUES('failed',0,'send_failed',NULL)",
            [],
        )
        .unwrap();
    for invalid in [
        "INSERT INTO rcs_media_send_status VALUES('failed-reason',0,'send_failed','failed')",
        "INSERT INTO rcs_media_send_status VALUES('not-sent-null',0,'not_sent',NULL)",
        "INSERT INTO rcs_media_send_status VALUES('sent-reason',0,'sent','rejected')",
        "INSERT INTO rcs_media_send_status VALUES('unknown-state',0,'failed',NULL)",
    ] {
        assert!(store.conn.execute(invalid, []).is_err(), "{invalid}");
    }
}

#[test]
fn schema_60_populated_57_upgrade_preserves_rows_objects_and_unrelated_state() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("populated-schema-57.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[57; 32]).unwrap();
    let command_id = CommandId::new().to_string();
    let client = Client::open(config.clone(), key()).unwrap();
    {
        let store = client.lock().unwrap();
        install_frozen_schema_57_send_status(&store.conn);
        assert_eq!(
            rcs_media_send_status_sql(&store.conn),
            EXPECTED_RCS_MEDIA_SEND_STATUS_57
        );
        store
                .conn
                .execute_batch(
                    "CREATE TABLE rcs_media_status_audit(message_id TEXT NOT NULL, state TEXT NOT NULL);
                     CREATE INDEX rcs_media_send_status_sent ON rcs_media_send_status(message_id) WHERE state='sent';
                     CREATE TRIGGER rcs_media_send_status_audit AFTER INSERT ON rcs_media_send_status BEGIN
                       INSERT INTO rcs_media_status_audit(message_id,state) VALUES(new.message_id,new.state);
                     END;
                     INSERT INTO rcs_media_send_status VALUES('sending',0,'sending',NULL);
                     INSERT INTO rcs_media_send_status VALUES('sent',0,'sent',NULL);
                     INSERT INTO rcs_media_send_status VALUES('not-sent-failed',0,'not_sent','failed');
                     INSERT INTO rcs_media_send_status VALUES('not-sent-mime',0,'not_sent','not_allowed_mime');
                     INSERT INTO rcs_media_send_status VALUES('not-sent-rejected',0,'not_sent','rejected');
                     INSERT INTO rcs_media_send_status VALUES('not-sent-too-large',0,'not_sent','too_large');
                     INSERT INTO rcs_media_send_status VALUES('unknown',0,'outcome_unknown',NULL);
                     INSERT INTO rcs_media_send_status VALUES('members',0,'members_changed',NULL);
                     DELETE FROM rcs_media_status_audit;
                     INSERT INTO rcs_google_media_refs VALUES('reference',0,X'0102');
                     INSERT INTO rcs_media_receive(message_id,attachment_index,attachment_id,state) VALUES('receive',0,'attachment','stored');
                     INSERT INTO rcs_media_receive_local(message_id,attachment_index,source_gateway_id,media_ref,media_type,display_name,plaintext_bytes) VALUES('receive-local',0,'gateway',X'0304','image/png','photo.png',2);
                     INSERT INTO rcs_media_retry_demand VALUES('retry',0,'gateway');
                     INSERT INTO rcs_media_tmp_dedup VALUES('google-tmp','tmp-command',0);
                     INSERT INTO pending_rcs_media_states(producer_device_id,message_id,attachment_index,terminal_sequence,terminal_state) VALUES('producer','pending',0,9,'failed');
                     INSERT INTO rcs_media_state_clocks(producer_device_id,message_id,attachment_index,terminal_sequence) VALUES('producer','clock',0,11);
                     INSERT INTO metadata(k,v) VALUES('schema-60-unrelated','preserved');",
                )
                .unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?1,0,'sim','{}',0)",
                    [&command_id],
                )
                .unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO attempts(command_id,state,attempted_at_ms,finalized_transport) VALUES(?1,'sent',17,'rcs')",
                    [&command_id],
                )
                .unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?1,0,'attachment','accepted','tmp')",
                    [&command_id],
                )
                .unwrap();
        store
            .conn
            .execute("UPDATE schema_meta SET version=57", [])
            .unwrap();

        let untouched_tables = [
            "command_ledger",
            "attempts",
            "metadata",
            "rcs_media_send_ledger",
            "rcs_google_media_refs",
            "rcs_media_receive",
            "rcs_media_receive_local",
            "rcs_media_retry_demand",
            "rcs_media_tmp_dedup",
            "pending_rcs_media_states",
            "rcs_media_state_clocks",
        ];
        let row_counts = |conn: &Connection| {
            untouched_tables.map(|table| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
            })
        };
        let before = row_counts(&store.conn);
        store
            .conn
            .execute_batch("SAVEPOINT schema_60_probe;")
            .unwrap();
        apply_rcs_media_send_status_migration_60(&store.conn).unwrap();
        assert_eq!(row_counts(&store.conn), before);
        assert_eq!(
            rcs_media_send_status_sql(&store.conn),
            EXPECTED_RCS_MEDIA_SEND_STATUS_60
        );
        store
            .conn
            .execute_batch("ROLLBACK TO schema_60_probe; RELEASE schema_60_probe;")
            .unwrap();
        assert_eq!(row_counts(&store.conn), before);
        assert_eq!(
            rcs_media_send_status_sql(&store.conn),
            EXPECTED_RCS_MEDIA_SEND_STATUS_57
        );
    }
    drop(client);

    let upgraded = Client::open(config.clone(), key()).unwrap();
    {
        let store = upgraded.lock().unwrap();
        assert_eq!(
            store
                .conn
                .query_row("SELECT version FROM schema_meta", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert_eq!(
            rcs_media_send_status_sql(&store.conn),
            EXPECTED_RCS_MEDIA_SEND_STATUS_60
        );
        let statuses = store
            .conn
            .prepare(
                "SELECT message_id,state,reason FROM rcs_media_send_status ORDER BY message_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            statuses,
            vec![
                ("members".into(), "members_changed".into(), None),
                (
                    "not-sent-failed".into(),
                    "not_sent".into(),
                    Some("failed".into())
                ),
                (
                    "not-sent-mime".into(),
                    "not_sent".into(),
                    Some("not_allowed_mime".into())
                ),
                (
                    "not-sent-rejected".into(),
                    "not_sent".into(),
                    Some("rejected".into())
                ),
                (
                    "not-sent-too-large".into(),
                    "not_sent".into(),
                    Some("too_large".into())
                ),
                ("sending".into(), "sending".into(), None),
                ("sent".into(), "sent".into(), None),
                ("unknown".into(), "outcome_unknown".into(), None),
            ]
        );
        store
            .conn
            .execute(
                "INSERT INTO rcs_media_send_status VALUES('new-failure',0,'send_failed',NULL)",
                [],
            )
            .unwrap();
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT state FROM rcs_media_status_audit WHERE message_id='new-failure'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "send_failed"
        );
        let index_plan = store
                .conn
                .prepare("EXPLAIN QUERY PLAN SELECT message_id FROM rcs_media_send_status WHERE state='sent'")
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .join("\n");
        assert!(
            index_plan.contains("rcs_media_send_status_sent"),
            "{index_plan}"
        );
        assert!(
            store
                .conn
                .execute(
                    "INSERT INTO rcs_media_send_status VALUES('new-failure',0,'send_failed',NULL)",
                    [],
                )
                .is_err(),
            "composite primary key must remain enforced"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT state FROM attempts WHERE command_id=?",
                    [&command_id],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "sent"
        );
        for (table, key_column, key) in [
            ("rcs_media_send_ledger", "command_id", command_id.as_str()),
            ("rcs_media_receive", "message_id", "receive"),
            ("rcs_media_receive_local", "message_id", "receive-local"),
            ("rcs_media_retry_demand", "message_id", "retry"),
            ("rcs_media_tmp_dedup", "google_tmp_id", "google-tmp"),
            ("pending_rcs_media_states", "message_id", "pending"),
            ("rcs_media_state_clocks", "message_id", "clock"),
            ("metadata", "k", "schema-60-unrelated"),
        ] {
            let count: i64 = store
                .conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {key_column}=?"),
                    [key],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "{table}");
        }
    }
    drop(upgraded);

    let reopened = Client::open(config, key()).unwrap();
    let store = reopened.lock().unwrap();
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT state FROM rcs_media_send_status WHERE message_id='new-failure'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "send_failed"
    );
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT reason FROM rcs_media_send_status WHERE message_id='not-sent-failed'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "failed"
    );
}

#[test]
fn schema_60_failed_copy_rolls_back_schema_57_rows_objects_and_version() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_meta(version INTEGER NOT NULL);
             INSERT INTO schema_meta VALUES(57);",
    )
    .unwrap();
    conn.execute_batch(EXPECTED_RCS_MEDIA_SEND_STATUS_57)
        .unwrap();
    conn.execute_batch(
            "CREATE TABLE rcs_media_status_audit(message_id TEXT NOT NULL);
             CREATE INDEX rcs_media_send_status_sent ON rcs_media_send_status(message_id) WHERE state='sent';
             CREATE TRIGGER rcs_media_send_status_audit AFTER INSERT ON rcs_media_send_status BEGIN
               INSERT INTO rcs_media_status_audit VALUES(new.message_id);
             END;
             PRAGMA ignore_check_constraints=ON;
             INSERT INTO rcs_media_send_status VALUES('invalid',0,'invalid-state',NULL);
             PRAGMA ignore_check_constraints=OFF;",
        )
        .unwrap();

    let tx = conn.transaction().unwrap();
    assert!(apply_rcs_media_send_status_migration_60(&tx).is_err());
    tx.rollback().unwrap();

    assert_eq!(
        conn.query_row("SELECT version FROM schema_meta", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        57
    );
    assert_eq!(
        rcs_media_send_status_sql(&conn),
        EXPECTED_RCS_MEDIA_SEND_STATUS_57
    );
    assert_eq!(
        conn.query_row(
            "SELECT state FROM rcs_media_send_status WHERE message_id='invalid'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap(),
        "invalid-state"
    );
    for object in ["rcs_media_send_status_sent", "rcs_media_send_status_audit"] {
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name=? AND type IN ('index','trigger')",
                [object],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1,
            "{object}"
        );
    }
    assert!(!table_exists(&conn, "rcs_media_send_status_60").unwrap());
}

#[test]
fn fresh_schema_creates_the_rcs_media_ledgers_with_their_state_constraints() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("fresh-54.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[55; 32]).unwrap(),
    )
    .unwrap();
    let store = client.lock().unwrap();
    for table in RCS_MEDIA_TABLES {
        assert!(table_exists(&store.conn, table).unwrap(), "{table}");
    }
    let rejected = store.conn.execute(
            "INSERT INTO rcs_media_send_status(message_id,attachment_index,state,reason) VALUES('m',0,'not_sent',NULL)",
            [],
        );
    assert!(rejected.is_err(), "not_sent requires a reason");
    let rejected = store.conn.execute(
            "INSERT INTO rcs_media_receive(message_id,attachment_index,attachment_id,state) VALUES('m',0,NULL,'sent')",
            [],
        );
    assert!(
        rejected.is_err(),
        "receive states exclude outgoing vocabulary"
    );
}

type RcsMappingRow = (
    String,
    String,
    i64,
    Vec<u8>,
    i64,
    i64,
    Option<i64>,
    Option<String>,
);
type RcsSendLedgerRow = (
    String,
    i64,
    Vec<u8>,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
);

#[test]
fn version_48_upgrade_preserves_rows_and_rejects_downgrade() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("schema-49.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let client = Client::open(config.clone(), DatabaseKey::new(&[17; 32]).unwrap()).unwrap();
    let mapping_conversation = ConversationId::new().to_string();
    let command_id = CommandId::new().to_string();
    let gateway_device_id = DeviceId::new().to_string();
    {
        let store = client.lock().unwrap();
        store.conn.execute(
                "INSERT INTO rcs_conversation_mappings VALUES(?1,'google-conversation','one_to_one',2,?2,7,10,NULL,NULL)",
                params![mapping_conversation.as_str(), vec![1_u8; 32]],
            ).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rcs_mapping_proofs VALUES(?1,7,'participant','region','self')",
                [mapping_conversation.as_str()],
            )
            .unwrap();
        store.conn.execute(
                "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?1,0,'sim','{}',0)",
                [command_id.as_str()],
            ).unwrap();
        store.conn.execute(
                "INSERT INTO attempts(command_id,state,attempted_at_ms,finalized_transport) VALUES(?1,'attempt_recorded',11,'rcs')",
                [command_id.as_str()],
            ).unwrap();
        store.conn.execute(
                "INSERT INTO rcs_send_ledger VALUES(?1,'tmp',7,?2,'google-conversation',12,13,'ack',NULL)",
                params![command_id.as_str(), vec![1_u8; 32]],
            ).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rcs_link_status_projection VALUES(?1,'linked',1,1,1,14,15,16,17)",
                [gateway_device_id.as_str()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rcs_link_eligibility_projection VALUES(?1,?2,'eligible',18,7,19,20)",
                params![gateway_device_id.as_str(), mapping_conversation.as_str()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rcs_capability_published VALUES('identity',21,'{}',22)",
                [],
            )
            .unwrap();
        store
            .conn
            .execute_batch(
                "DROP TABLE rcs_message_status;
                     DROP TABLE rcs_lane_ownership;
                     DROP TABLE rcs_conversation_metadata;
                 DROP TABLE rcs_message_identities;
                 DROP TABLE rcs_provider_detectors;
                 UPDATE schema_meta SET version=48;",
            )
            .unwrap();
    }
    drop(client);
    let upgraded = Client::open(config.clone(), DatabaseKey::new(&[17; 32]).unwrap()).unwrap();
    let store = upgraded.lock().unwrap();
    let mapping: RcsMappingRow = store
            .conn
            .query_row(
                "SELECT google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code FROM rcs_conversation_mappings WHERE peppy_conversation_id=?",
                [mapping_conversation.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
            )
            .unwrap();
    assert_eq!(
        mapping,
        (
            "google-conversation".into(),
            "one_to_one".into(),
            2,
            vec![1; 32],
            7,
            10,
            None,
            None
        )
    );
    let proof: (i64, String, String, String) = store.conn.query_row(
            "SELECT mapping_revision,canonical_participant,identity_region,own_identity FROM rcs_mapping_proofs WHERE peppy_conversation_id=?",
            [mapping_conversation.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).unwrap();
    assert_eq!(
        proof,
        (7, "participant".into(), "region".into(), "self".into())
    );
    let ledger: RcsSendLedgerRow = store.conn.query_row(
            "SELECT tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms,transport_ack_at_ms,transport_ack_code,retry_of_command_id FROM rcs_send_ledger WHERE command_id=?",
            [command_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
        ).unwrap();
    assert_eq!(
        ledger,
        (
            "tmp".into(),
            7,
            vec![1; 32],
            "google-conversation".into(),
            12,
            Some(13),
            Some("ack".into()),
            None
        )
    );
    let status: (String, i64, i64, i64, i64, i64, i64, i64) = store.conn.query_row(
            "SELECT state,availability,health,phone_responsive,observed_at_ms,capability_revision,feature_bits,producer_sequence FROM rcs_link_status_projection WHERE gateway_device_id=?",
            [gateway_device_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
        ).unwrap();
    assert_eq!(status, ("linked".into(), 1, 1, 1, 14, 15, 16, 17));
    let eligibility: (String, i64, i64, i64, i64) = store.conn.query_row(
            "SELECT eligibility,feature_bits,mapping_revision,observed_at_ms,producer_sequence FROM rcs_link_eligibility_projection WHERE gateway_device_id=? AND conversation_id=?",
            params![gateway_device_id, mapping_conversation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).unwrap();
    assert_eq!(eligibility, ("eligible".into(), 18, 7, 19, 20));
    let published: (i64, String, i64) = store.conn.query_row(
            "SELECT revision,body,published_at_ms FROM rcs_capability_published WHERE identity='identity'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
    assert_eq!(published, (21, "{}".into(), 22));
    let finalized_transport: String = store
        .conn
        .query_row(
            "SELECT finalized_transport FROM attempts WHERE command_id=?",
            [command_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(finalized_transport, "rcs");
    let table: String = store
        .conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='rcs_lane_ownership'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(table, "rcs_lane_ownership");
    store
        .conn
        .execute("UPDATE schema_meta SET version=?", [SCHEMA_VERSION + 1])
        .unwrap();
    drop(store);
    drop(upgraded);
    assert!(matches!(
        Client::open(config, DatabaseKey::new(&[17; 32]).unwrap()),
        Err(Error::UnsupportedSchema)
    ));
}

fn webhook_test_client() -> (tempfile::TempDir, Client) {
    let directory = tempfile::tempdir().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("webhooks.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[1; 32]).unwrap(),
    )
    .unwrap();
    (directory, client)
}

fn webhook_test_message(sequence: u64, direction: Direction) -> MessagePayload {
    MessagePayload {
        reply_to: None,
        record: MessageRecord {
            message_id: MessageId::new(),
            conversation_id: ConversationId::new(),
            source_sequence: SourceSequence(sequence),
            attachments: Vec::new(),
        },
        source_device_id: DeviceId::new(),
        provider_message_id: None,
        sender_address: None,
        recipients: Vec::new(),
        subject: None,
        body: format!("message {sequence}"),
        transport: Transport::Sms,
        direction,
        rcs_capture: false,
        imported: false,
        sent_at_ms: None,
        ordered_at_ms: None,
        mms_context: None,
    }
}

#[test]
fn send_command_group_fields_serialize_only_when_present() {
    let message = webhook_test_message(1, Direction::Outgoing);
    let plain = PrivatePayload::SendCommand {
        message: message.clone(),
        expected_member_revision: None,
        group_create: None,
    };
    let json = serde_json::to_value(&plain).unwrap();
    assert!(json.get("expected_member_revision").is_none());
    assert!(json.get("group_create").is_none());
    // The pre-M4 shape parses to the same payload.
    assert_eq!(
        serde_json::from_value::<PrivatePayload>(json).unwrap(),
        plain
    );

    let group = PrivatePayload::SendCommand {
        message,
        expected_member_revision: Some(3),
        group_create: Some(GroupCreateRequest {
            name: Some("Weekend".to_owned()),
            confirm_duplicate: false,
        }),
    };
    let json = serde_json::to_value(&group).unwrap();
    assert_eq!(json["expected_member_revision"], 3);
    assert_eq!(json["group_create"]["name"], "Weekend");
    assert!(json["group_create"].get("confirm_duplicate").is_none());
    assert_eq!(
        serde_json::from_value::<PrivatePayload>(json).unwrap(),
        group
    );
}

#[test]
fn command_payload_carries_group_fields_only_on_text_only_sends() {
    let fields = GroupSendFields {
        expected_member_revision: Some(2),
        group_create: None,
    };
    let mut text = webhook_test_message(1, Direction::Outgoing);
    text.transport = Transport::Mms;
    assert_eq!(
        command_payload(text.clone(), Transport::Mms, Some(fields.clone())),
        PrivatePayload::SendCommand {
            message: text.clone(),
            expected_member_revision: Some(2),
            group_create: None,
        }
    );
    // A group send with media preserves the composer-proved group fields.
    let mut media = text.clone();
    media.record.attachments = vec![AttachmentReference {
        attachment_id: AttachmentId::new(),
        pending: false,
    }];
    assert_eq!(
        command_payload(media.clone(), Transport::Mms, Some(fields)),
        PrivatePayload::SendMmsCommand {
            message: media,
            media: Vec::new(),
            expected_member_revision: Some(2),
            group_create: None,
        }
    );
    // A one-to-one send carries no group fields.
    let plain = webhook_test_message(2, Direction::Outgoing);
    assert_eq!(
        command_payload(plain.clone(), Transport::Sms, None),
        PrivatePayload::SendCommand {
            message: plain,
            expected_member_revision: None,
            group_create: None,
        }
    );
}

fn insert_webhook_test_message(client: &Client, sequence: u64, direction: Direction) {
    let store = client.lock().unwrap();
    assert_eq!(
        insert_message(&store.conn, &webhook_test_message(sequence, direction)).unwrap(),
        Inserted::New
    );
}

#[test]
fn messages_since_bounded_respects_cap_and_cancelled_anchor() {
    let (_directory, client) = webhook_test_client();
    let conversation = ConversationId::new();
    let mut ids = Vec::new();
    {
        let store = client.lock().unwrap();
        for sequence in 1..=3 {
            let mut message = webhook_test_message(sequence, Direction::Incoming);
            message.record.conversation_id = conversation;
            ids.push(message.record.message_id);
            insert_message(&store.conn, &message).unwrap();
        }
    }
    let within = client
        .messages_since_bounded(conversation, ids[1], 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        within
            .iter()
            .map(|m| m.payload.record.message_id)
            .collect::<Vec<_>>(),
        ids[1..]
    );
    assert!(
        client
            .messages_since_bounded(conversation, ids[0], 2)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        client
            .messages_since_bounded(conversation, ids[2], 0)
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    assert!(matches!(
        client.messages_since_bounded(conversation, MessageId::new(), 2),
        Err(Error::InvalidRequest("history anchor"))
    ));
    {
        let store = client.lock().unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES(?,?,?,'confirmed')",
                    params![ids[0].to_string(), CommandId::new().to_string(), DeviceId::new().to_string()],
                )
                .unwrap();
    }
    let after = client
        .messages_since_bounded(conversation, ids[0], 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        after
            .iter()
            .map(|m| m.payload.record.message_id)
            .collect::<Vec<_>>(),
        ids[1..]
    );
}

#[test]
fn latest_message_local_order_is_zero_for_an_empty_database() {
    let (_directory, client) = webhook_test_client();

    assert_eq!(client.latest_message_local_order().unwrap(), 0);
    let page = client.incoming_messages_after(0, 20).unwrap();
    assert!(page.messages.is_empty());
    assert_eq!(page.scanned_through, 0);
}

#[test]
fn incoming_messages_are_ordered_exclude_outgoing_and_use_an_exclusive_cursor() {
    let (_directory, client) = webhook_test_client();
    insert_webhook_test_message(&client, 1, Direction::Incoming);
    insert_webhook_test_message(&client, 2, Direction::Outgoing);
    insert_webhook_test_message(&client, 3, Direction::Incoming);

    assert_eq!(client.latest_message_local_order().unwrap(), 3);
    let messages = client.incoming_messages_after(1, 20).unwrap();
    assert_eq!(
        messages
            .messages
            .iter()
            .map(|(local_order, payload)| (*local_order, payload.body.as_str()))
            .collect::<Vec<_>>(),
        vec![(3, "message 3")]
    );
    assert_eq!(
        client
            .incoming_messages_after(0, 20)
            .unwrap()
            .messages
            .iter()
            .map(|(local_order, _)| *local_order)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
}

#[test]
fn incoming_messages_limit_is_bounded() {
    let (_directory, client) = webhook_test_client();
    for sequence in 1..=3 {
        insert_webhook_test_message(&client, sequence, Direction::Incoming);
    }

    assert_eq!(
        client.incoming_messages_after(0, 0).unwrap().messages.len(),
        1
    );
    assert_eq!(
        client.incoming_messages_after(0, 2).unwrap().messages.len(),
        2
    );
}

#[test]
fn incoming_messages_after_a_full_page_returns_each_message_once() {
    let (_directory, client) = webhook_test_client();
    for sequence in 1..=201 {
        insert_webhook_test_message(&client, sequence, Direction::Incoming);
    }

    let first = client.incoming_messages_after(0, 200).unwrap();
    let second = client
        .incoming_messages_after(first.scanned_through, 200)
        .unwrap();

    assert_eq!(first.messages.len(), 200);
    assert_eq!(first.scanned_through, 200);
    assert_eq!(second.messages.len(), 1);
    assert_eq!(second.scanned_through, 201);
    assert_eq!(
        first
            .messages
            .iter()
            .chain(&second.messages)
            .map(|(local_order, _)| *local_order)
            .collect::<Vec<_>>(),
        (1..=201).collect::<Vec<_>>(),
    );
}

#[test]
fn incoming_messages_stop_at_the_last_returned_message() {
    let (_directory, client) = webhook_test_client();
    for (sequence, direction) in [
        (1, Direction::Incoming),
        (2, Direction::Outgoing),
        (3, Direction::Incoming),
        (4, Direction::Outgoing),
        (5, Direction::Incoming),
    ] {
        insert_webhook_test_message(&client, sequence, direction);
    }

    let first = client.incoming_messages_after(0, 2).unwrap();
    let second = client
        .incoming_messages_after(first.scanned_through, 2)
        .unwrap();

    assert_eq!(first.scanned_through, 3);
    assert_eq!(
        first
            .messages
            .iter()
            .map(|(local_order, _)| *local_order)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
    assert_eq!(second.scanned_through, 5);
    assert_eq!(
        second
            .messages
            .iter()
            .map(|(local_order, _)| *local_order)
            .collect::<Vec<_>>(),
        vec![5]
    );
}

#[test]
fn incoming_messages_scan_through_an_outgoing_only_tail() {
    let (_directory, client) = webhook_test_client();
    insert_webhook_test_message(&client, 1, Direction::Incoming);
    insert_webhook_test_message(&client, 2, Direction::Outgoing);

    let page = client.incoming_messages_after(1, 20).unwrap();
    assert!(page.messages.is_empty());
    assert_eq!(page.scanned_through, 2);
}

#[test]
fn malformed_scan_payload_kinds_remain_strict_known_events() {
    assert!(is_known_private_payload_kind("contact_scan_request"));
    assert!(is_known_private_payload_kind("contact_scan_result"));
    assert!(!is_known_private_payload_kind("future_contact_event"));
}

#[test]
fn schema_44_upgrade_preserves_unblock_requests_with_nonactionable_epoch() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("schema-44.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = DatabaseKey::new(&[45; 32]).unwrap();
    let request_id = uuid::Uuid::new_v4();
    let client = Client::open(config.clone(), key).unwrap();
    {
        let store = client.lock().unwrap();
        store.conn.execute(
                "INSERT INTO sender_unblock_requests(request_id,conversation_id,target_device_id,numbers,status,historical,created_at_ms) VALUES(?,?,?,?, 'pending',0,1)",
                params![request_id.to_string(), ConversationId::new().to_string(), DeviceId::new().to_string(), "[\"+15555550100\"]"],
            ).unwrap();
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute("UPDATE schema_meta SET version=44", [])
            .unwrap();
    }
    drop(client);

    let upgraded = Client::open(config, DatabaseKey::new(&[45; 32]).unwrap()).unwrap();
    let store = upgraded.lock().unwrap();
    let (version, epoch): (i64, i64) = store.conn.query_row(
            "SELECT (SELECT version FROM schema_meta),key_epoch FROM sender_unblock_requests WHERE request_id=?",
            [request_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
    assert_eq!((version, epoch), (SCHEMA_VERSION, 0));
}

#[test]
fn migration_47_backfills_only_real_attempts_from_the_rcs_ledger() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("schema-46.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = DatabaseKey::new(&[46; 32]).unwrap();
    let client = Client::open(config.clone(), key).unwrap();
    let carrier = CommandId::new();
    let rcs = CommandId::new();
    let preallocated = CommandId::new();
    {
        let store = client.lock().unwrap();
        for command_id in [carrier, rcs] {
            store.conn.execute(
                    "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,0,'sim','{}',0)",
                    [command_id.to_string()],
                ).unwrap();
            store.conn.execute(
                    "INSERT INTO attempts(command_id,state,attempted_at_ms,finalized_transport) VALUES(?,'attempt_recorded',0,'carrier')",
                    [command_id.to_string()],
                ).unwrap();
        }
        for command_id in [rcs, preallocated] {
            store.conn.execute(
                    "INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms) VALUES(?,?,1,?,'google',0)",
                    params![command_id.to_string(), uuid::Uuid::new_v4().to_string(), vec![0_u8; 32]],
                ).unwrap();
        }
        store
            .conn
            .execute_batch(
                "DROP TABLE rcs_link_status_projection;
                 DROP TABLE rcs_link_eligibility_projection;
                 DROP TABLE rcs_capability_published;
                 DROP TABLE rcs_provider_detectors;
                 DROP TABLE rcs_message_identities;
                 DROP TABLE rcs_message_status;
                 DROP TABLE rcs_lane_ownership;
                 DROP TABLE rcs_conversation_metadata;
                 ALTER TABLE attempts DROP COLUMN finalized_transport;
                 UPDATE schema_meta SET version=46;",
            )
            .unwrap();
    }
    drop(client);

    let reopened = Client::open(config.clone(), DatabaseKey::new(&[46; 32]).unwrap()).unwrap();
    drop(reopened);
    let conn = Connection::open(&config.database_path).unwrap();
    apply_database_key(&conn, &DatabaseKey::new(&[46; 32]).unwrap()).unwrap();
    let transport = |command_id: CommandId| {
        conn.query_row(
            "SELECT finalized_transport FROM attempts WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    assert_eq!(transport(carrier), "carrier");
    assert_eq!(transport(rcs), "rcs");
    let preallocated_attempts: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE command_id=?",
            [preallocated.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(preallocated_attempts, 0);
}

#[test]
fn production_46_upgrade_installs_rcs_schema_without_losing_preferences() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("production-46.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[50; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let preferences = NotificationPreferences {
        preview: NotificationPreview::Hidden,
        show_source: true,
        ..Default::default()
    };
    client
        .set_notification_preferences(preferences.clone())
        .unwrap();
    let command_id = CommandId::new();
    {
        let store = client.lock().unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,0,'sim','{}',0)",
                    [command_id.to_string()],
                )
                .unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO attempts(command_id,state,attempted_at_ms,finalized_transport) VALUES(?,'attempt_recorded',0,'carrier')",
                    [command_id.to_string()],
                )
                .unwrap();
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute("UPDATE schema_meta SET version=46", [])
            .unwrap();
    }
    drop(client);

    let upgraded = Client::open(config, key()).unwrap();
    let store = upgraded.lock().unwrap();
    let (version, show_source, transport): (i64, bool, String) = store
        .conn
        .query_row(
            "SELECT (SELECT version FROM schema_meta),
                        (SELECT show_source FROM notification_preferences WHERE id=1),
                        (SELECT finalized_transport FROM attempts WHERE command_id=?)",
            [command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert!(show_source);
    assert_eq!(transport, "carrier");
    for table in [
        "rcs_conversation_mappings",
        "rcs_mapping_proofs",
        "rcs_send_ledger",
        "rcs_link_status_projection",
        "rcs_link_eligibility_projection",
        "rcs_capability_published",
        "rcs_lane_ownership",
        "rcs_message_identities",
        "rcs_provider_detectors",
        "rcs_message_status",
        "rcs_conversation_metadata",
    ] {
        assert!(table_exists(&store.conn, table).unwrap(), "missing {table}");
    }
}

#[test]
fn feature_49_upgrade_preserves_rcs_rows_and_adds_show_source() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("feature-49.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[49; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    let conversation_id = ConversationId::new().to_string();
    {
        let store = client.lock().unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms) VALUES(?,'google','one_to_one',1,?,1,0)",
                    params![conversation_id, vec![0_u8; 32]],
                )
                .unwrap();
        store
            .conn
            .execute_batch(
                "ALTER TABLE notification_preferences DROP COLUMN show_source;
                     UPDATE schema_meta SET version=49;",
            )
            .unwrap();
    }
    drop(client);

    let upgraded = Client::open(config, key()).unwrap();
    let store = upgraded.lock().unwrap();
    assert_eq!(
        store
            .conn
            .query_row("SELECT version FROM schema_meta", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    assert!(column_exists(&store.conn, "notification_preferences", "show_source").unwrap());
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM rcs_conversation_mappings",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn migration_47_adds_draft_branch_closed_for_fresh_and_upgraded_databases() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("schema-47.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let fresh = Client::open(config.clone(), DatabaseKey::new(&[47; 32]).unwrap()).unwrap();
    {
        let store = fresh.lock().unwrap();
        let exists: bool = store
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('draft_sync') WHERE name='branch_closed')",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
        assert!(exists);
        store
            .conn
            .execute_batch("ALTER TABLE draft_sync DROP COLUMN branch_closed")
            .unwrap();
        store
            .conn
            .execute("UPDATE schema_meta SET version=46", [])
            .unwrap();
    }
    drop(fresh);

    let upgraded = Client::open(config, DatabaseKey::new(&[47; 32]).unwrap()).unwrap();
    let store = upgraded.lock().unwrap();
    let exists: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('draft_sync') WHERE name='branch_closed')",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert!(exists);
}

#[test]
fn mms_payloads_register_every_cleanup_blocking_attachment_reference() {
    let original = AttachmentId::new();
    let preview = AttachmentId::new();
    let binding = AttachmentId::new();
    let message = MessagePayload {
        reply_to: None,
        record: MessageRecord {
            message_id: MessageId::new(),
            conversation_id: ConversationId::new(),
            source_sequence: SourceSequence(1),
            attachments: vec![AttachmentReference {
                attachment_id: original,
                pending: false,
            }],
        },
        source_device_id: DeviceId::new(),
        provider_message_id: None,
        sender_address: None,
        recipients: Vec::new(),
        body: String::new(),
        subject: None,
        transport: Transport::Mms,
        direction: Direction::Incoming,
        rcs_capture: false,
        imported: false,
        sent_at_ms: None,
        ordered_at_ms: None,
        mms_context: None,
    };
    let descriptor = |attachment_id| MediaDescriptor {
        attachment_id,
        remote_object_id: "remote".into(),
        media_type: "image/png".into(),
        display_name: "image.png".into(),
        plaintext_bytes: 1,
        ciphertext_bytes: 1,
        ciphertext_sha256: "a".repeat(64),
        stream_version: media::STREAM_VERSION,
        file_key: [0; 32],
    };
    let metadata = MmsMediaMeta {
        attachment_id: original,
        width: None,
        height: None,
        duration_ms: None,
        thumbnail: Some(descriptor(preview)),
    };

    assert_eq!(
        payload_attachment_ids(&PrivatePayload::MmsMessage {
            message: message.clone(),
            media: Vec::new(),
            media_meta: vec![metadata.clone()],
        }),
        vec![original, preview]
    );
    assert_eq!(
        payload_attachment_ids(&PrivatePayload::MmsDeferredPreview {
            message: message.clone(),
            originals: Vec::new(),
            media_meta: vec![metadata],
        }),
        vec![preview]
    );
    assert_eq!(
        payload_attachment_ids(&PrivatePayload::MmsMediaBinding {
            message_id: message.record.message_id,
            source_device_id: message.source_device_id,
            attachment: descriptor(binding),
        }),
        vec![binding]
    );
}

#[test]
fn legacy_notification_wire_without_icon_deserializes() {
    let wire: NotificationWire = serde_json::from_value(json!({
            "target": { "sourceDeviceId": Uuid::new_v4().to_string(), "notificationKey": "key", "lifetime": Uuid::new_v4().to_string() },
            "instance": "instance", "package_name": "com.example.app", "app_name": "App",
            "title": "Title", "text": "Body", "category": null, "posted_at": 1, "dismissible": true
        })).unwrap();
    assert_eq!(wire.app_icon_png_base64, None);
}

#[test]
fn corrupt_notification_icons_are_rejected_by_live_and_snapshot_reducers() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("notification-reducer.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[34; 32]).unwrap(),
    )
    .unwrap();
    let store = client.lock().unwrap();
    let conn = &store.conn;
    let producer = DeviceId::new();
    let wire = NotificationWire {
        target: NotificationTarget {
            source_device_id: producer.to_string(),
            notification_key: "corrupt-icon".into(),
            lifetime: uuid::Uuid::new_v4().to_string(),
        },
        instance: "instance".into(),
        package_name: "com.example.mail".into(),
        app_name: "Mail".into(),
        app_icon_png_base64: Some("not-a-png".into()),
        title: "Title".into(),
        text: "Text".into(),
        category: None,
        posted_at: 1,
        dismissible: true,
        mark_read_supported: false,
    };
    assert!(
        !notifications::apply_notification_payload(
            conn,
            PrivatePayload::NotificationPosted {
                notification: wire.clone()
            },
            producer,
            1,
            false,
            1,
        )
        .unwrap()
    );
    assert!(
        !snapshot_projection::reduce(
            conn,
            1,
            &DeviceId::new().to_string(),
            &producer.to_string(),
            1,
            PrivatePayload::NotificationPosted {
                notification: wire.clone()
            },
        )
        .unwrap()
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM notifications", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM projection_notifications", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
    let valid_wire = NotificationWire {
        app_icon_png_base64: Some(STANDARD.encode([
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 32, 0, 0, 0, 32,
        ])),
        ..wire
    };
    assert!(
        notifications::apply_notification_payload(
            conn,
            PrivatePayload::NotificationPosted {
                notification: valid_wire.clone()
            },
            producer,
            1,
            false,
            1,
        )
        .unwrap()
    );
    assert!(
        snapshot_projection::reduce(
            conn,
            1,
            &DeviceId::new().to_string(),
            &producer.to_string(),
            1,
            PrivatePayload::NotificationPosted {
                notification: valid_wire
            },
        )
        .unwrap()
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM notifications", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM projection_notifications", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        1
    );
}

#[test]
fn notification_removal_clears_icons_in_live_and_staged_rows() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(MIGRATION_9).unwrap();
    snapshot_projection::initialize(&conn).unwrap();
    apply_migration_33(&conn).unwrap();
    let target = NotificationTarget {
        source_device_id: DeviceId::new().to_string(),
        notification_key: "removed-icon".into(),
        lifetime: uuid::Uuid::new_v4().to_string(),
    };
    let wire = NotificationWire {
        target: target.clone(),
        instance: "instance".into(),
        package_name: "com.example.mail".into(),
        app_name: "Mail".into(),
        app_icon_png_base64: Some("iVBORw0KGgoAAAANSUhEUgAAACAAAAAg".into()),
        title: "Title".into(),
        text: "Text".into(),
        category: None,
        posted_at: 1,
        dismissible: true,
        mark_read_supported: false,
    };
    conn.execute(
            "INSERT INTO notifications(source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,seen,removed,source_sequence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![target.source_device_id, target.notification_key, target.lifetime, wire.instance, wire.package_name, wire.app_name, wire.app_icon_png_base64, wire.title, wire.text, wire.category, wire.posted_at, wire.dismissible, 0_i64, 0_i64, 1_i64],
        ).unwrap();
    conn.execute(
            "INSERT INTO projection_notifications(generation,source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,removed,source_sequence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![1_i64, target.source_device_id, target.notification_key, target.lifetime, wire.instance, wire.package_name, wire.app_name, wire.app_icon_png_base64, wire.title, wire.text, wire.category, wire.posted_at, wire.dismissible, 0_i64, 1_i64],
        ).unwrap();
    notifications::remove_applied(&conn, &target, 2).unwrap();
    snapshot_projection::stage_removal(&conn, 1, &target, 2).unwrap();
    for table in ["notifications", "projection_notifications"] {
        let row: (i64, String, String, Option<String>) = conn.query_row(
                &format!("SELECT removed,title,text,app_icon_png_base64 FROM {table} WHERE notification_key='removed-icon'"),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            ).unwrap();
        assert_eq!(row, (1, String::new(), String::new(), None));
    }
}

#[test]
fn migration_33_upgrades_real_schema_32_notification_rows() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("v32-notifications.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[33; 32]).unwrap();
    let source = DeviceId::new().to_string();
    let lifetime = uuid::Uuid::new_v4().to_string();
    let client = Client::open(config.clone(), key()).unwrap();
    {
        let store = client.lock().unwrap();
        store.conn.execute(
                "INSERT INTO notifications(source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,seen,removed,source_sequence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                params![source, "live", lifetime, "instance", "com.example.mail", "Mail", "old-icon", "Live title", "Live text", "mail", 42_i64, 1_i64, 1_i64, 0_i64, 7_i64],
            ).unwrap();
        store.conn.execute(
                "INSERT INTO projection_notifications(generation,source_device_id,notification_key,lifetime,instance,package_name,app_name,app_icon_png_base64,title,text,category,posted_at,dismissible,removed,source_sequence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                params![8_i64, source, "staged", uuid::Uuid::new_v4().to_string(), "instance", "com.example.mail", "Mail", "old-icon", "Staged title", "Staged text", "mail", 43_i64, 1_i64, 0_i64, 8_i64],
            ).unwrap();
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute_batch(
                "ALTER TABLE notifications DROP COLUMN app_icon_png_base64;
                 ALTER TABLE projection_notifications DROP COLUMN app_icon_png_base64;
                 UPDATE schema_meta SET version=32;",
            )
            .unwrap();
    }
    drop(client);

    let upgraded = Client::open(config, key()).unwrap();
    let store = upgraded.lock().unwrap();
    for (table, key, title, sequence) in [
        ("notifications", "live", "Live title", 7_i64),
        ("projection_notifications", "staged", "Staged title", 8_i64),
    ] {
        let row: (String, String, i64, Option<String>) = store.conn.query_row(
                &format!("SELECT package_name,title,source_sequence,app_icon_png_base64 FROM {table} WHERE notification_key=?"),
                [key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            ).unwrap();
        assert_eq!(
            row,
            ("com.example.mail".into(), title.into(), sequence, None)
        );
    }
    assert_eq!(
        store
            .conn
            .query_row("SELECT version FROM schema_meta", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
}

#[test]
fn send_status_timestamp_is_optional_on_the_private_wire() {
    let command_id = CommandId::new();
    let legacy: PrivatePayload = serde_json::from_value(json!({
        "kind": "send_status",
        "command_id": command_id,
        "state": "sent",
    }))
    .unwrap();
    assert!(matches!(
        legacy,
        PrivatePayload::SendStatus { at_ms: None, .. }
    ));

    let encoded = serde_json::to_value(PrivatePayload::SendStatus {
        command_id,
        state: SendState::Sent,
        at_ms: Some(1_725_363_180_000),
        reason: None,
    })
    .unwrap();
    assert_eq!(encoded["at_ms"], 1_725_363_180_000_i64);

    let encoded = serde_json::to_value(PrivatePayload::SendStatus {
        command_id,
        state: SendState::Sent,
        at_ms: None,
        reason: None,
    })
    .unwrap();
    assert!(encoded.get("at_ms").is_none());
    assert!(encoded.get("reason").is_none());

    let encoded = serde_json::to_value(PrivatePayload::SendStatus {
        command_id,
        state: SendState::FailedBeforeSubmission,
        at_ms: None,
        reason: Some(SendRefusalReason::MembersChanged),
    })
    .unwrap();
    assert_eq!(encoded["reason"], "members_changed");
}

#[test]
fn a_status_without_a_reason_keeps_the_recorded_refusal() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE send_status(command_id TEXT NOT NULL, producer_device_id TEXT NOT NULL, producer_sequence INTEGER NOT NULL, state TEXT NOT NULL, status_at_ms INTEGER, refusal_reason TEXT, PRIMARY KEY(command_id, producer_device_id));",
        )
        .unwrap();
    let command_id = CommandId::new();
    let producer = DeviceId::new();

    upsert_status(
        &conn,
        command_id,
        producer,
        1,
        SendState::PersistedGateway,
        None,
        Some(SendRefusalReason::CreateNotRcs),
    )
    .unwrap();
    upsert_status(&conn, command_id, producer, 2, SendState::Sent, None, None).unwrap();
    let stored: (String, Option<String>) = conn
        .query_row(
            "SELECT state,refusal_reason FROM send_status WHERE command_id=?",
            [command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        stored,
        (
            state_code(SendState::Sent).into(),
            Some("create_not_rcs".into())
        )
    );
    assert_eq!(
        refusal_from_code("create_not_rcs").unwrap(),
        SendRefusalReason::CreateNotRcs
    );
}

#[test]
fn status_timestamp_accepts_only_positive_values() {
    assert_eq!(valid_status_timestamp(Some(1)), Some(1));
    assert_eq!(valid_status_timestamp(Some(0)), None);
    assert_eq!(valid_status_timestamp(Some(-1)), None);
    assert_eq!(valid_status_timestamp(None), None);
}

#[test]
fn newer_status_without_time_clears_while_duplicate_and_older_events_preserve_time() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE send_status(command_id TEXT NOT NULL, producer_device_id TEXT NOT NULL, producer_sequence INTEGER NOT NULL, state TEXT NOT NULL, status_at_ms INTEGER, refusal_reason TEXT, PRIMARY KEY(command_id, producer_device_id));",
        )
        .unwrap();
    let command_id = CommandId::new();
    let producer = DeviceId::new();

    upsert_status(
        &conn,
        command_id,
        producer,
        2,
        SendState::Sent,
        Some(20),
        None,
    )
    .unwrap();
    upsert_status(
        &conn,
        command_id,
        producer,
        2,
        SendState::Delivered,
        None,
        None,
    )
    .unwrap();
    upsert_status(
        &conn,
        command_id,
        producer,
        1,
        SendState::FailedBeforeSubmission,
        Some(10),
        None,
    )
    .unwrap();
    let stored: (String, Option<i64>) = conn
            .query_row(
                "SELECT state,status_at_ms FROM send_status WHERE command_id=? AND producer_device_id=?",
                params![command_id.to_string(), producer.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
    assert_eq!(stored, (state_code(SendState::Sent).into(), Some(20)));

    upsert_status(
        &conn,
        command_id,
        producer,
        3,
        SendState::Delivered,
        None,
        None,
    )
    .unwrap();
    let stored: (String, Option<i64>) = conn
            .query_row(
                "SELECT state,status_at_ms FROM send_status WHERE command_id=? AND producer_device_id=?",
                params![command_id.to_string(), producer.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
    assert_eq!(stored, (state_code(SendState::Delivered).into(), None));
}

#[test]
fn message_status_select_pairs_earliest_command_state_and_time() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE messages(local_order INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, conversation_id TEXT NOT NULL, effective_conversation_id TEXT NOT NULL, payload TEXT NOT NULL, seen INTEGER NOT NULL, sort_at_ms INTEGER NOT NULL); \
             CREATE TABLE commands(command_id TEXT PRIMARY KEY, message_id TEXT NOT NULL, gateway_device_id TEXT NOT NULL); \
             CREATE TABLE send_status(command_id TEXT NOT NULL, producer_device_id TEXT NOT NULL, producer_sequence INTEGER NOT NULL, state TEXT NOT NULL, status_at_ms INTEGER, refusal_reason TEXT, PRIMARY KEY(command_id, producer_device_id)); \
             CREATE TABLE send_cancellations(message_id TEXT PRIMARY KEY, command_id TEXT NOT NULL, target_gateway_id TEXT NOT NULL, state TEXT NOT NULL); \
             CREATE TABLE suppressed_duplicate_messages(message_id TEXT PRIMARY KEY, canonical_message_id TEXT NOT NULL, effective_conversation_id TEXT NOT NULL); \
             CREATE TABLE outbox(command_id TEXT UNIQUE, state TEXT NOT NULL);",
        )
        .unwrap();
    let conversation_id = ConversationId::new();
    let message_id = MessageId::new();
    let gateway_id = DeviceId::new();
    conn.execute(
            "INSERT INTO messages(local_order,id,conversation_id,effective_conversation_id,payload,seen,sort_at_ms) VALUES(1,?,?2,?2, '{}',1,1)",
            params![message_id.to_string(), conversation_id.to_string()],
        )
        .unwrap();
    for (command_id, state, status_at_ms) in [
        ("first", state_code(SendState::Sent), 10_i64),
        ("second", state_code(SendState::Delivered), 20_i64),
    ] {
        conn.execute(
            "INSERT INTO commands(command_id,message_id,gateway_device_id) VALUES(?,?,?)",
            params![command_id, message_id.to_string(), gateway_id.to_string()],
        )
        .unwrap();
        conn.execute(
                "INSERT INTO send_status(command_id,producer_device_id,producer_sequence,state,status_at_ms) VALUES(?,?,1,?,?)",
                params![command_id, gateway_id.to_string(), state, status_at_ms],
            )
            .unwrap();
    }

    let selected = conn
        .query_row(
            MESSAGE_FULL_SELECT,
            params![conversation_id.to_string()],
            message_row,
        )
        .unwrap();
    assert_eq!(selected.2.as_deref(), Some(state_code(SendState::Sent)));
    assert_eq!(selected.3, Some(10));
    assert_eq!(selected.4, None);

    conn.execute("DELETE FROM send_status WHERE command_id='first'", [])
        .unwrap();
    conn.execute(
        "INSERT INTO outbox(command_id,state) VALUES('second','pending')",
        [],
    )
    .unwrap();
    let selected = conn
        .query_row(
            MESSAGE_FULL_SELECT,
            params![conversation_id.to_string()],
            message_row,
        )
        .unwrap();
    assert_eq!(
        selected.2.as_deref(),
        Some(state_code(SendState::Delivered))
    );
    assert_eq!(selected.3, Some(20));
    assert_eq!(selected.5.as_deref(), Some("pending"));
}

#[test]
fn cancellation_migration_59_converges_on_a_partially_upgraded_layout() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE send_cancellations(message_id TEXT PRIMARY KEY, command_id TEXT NOT NULL, target_gateway_id TEXT NOT NULL, state TEXT NOT NULL, staged_state TEXT CHECK(staged_state IN ('confirmed','too_late','unknown'))); \
             CREATE TABLE send_cancellation_capabilities(device_id TEXT PRIMARY KEY, supported INTEGER NOT NULL, key_epoch INTEGER NOT NULL, producer_sequence INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
    apply_send_cancellation_migration_59(&conn).unwrap();
    apply_send_cancellation_migration_59(&conn).unwrap();
    assert!(column_exists(&conn, "send_cancellations", "staged_state").unwrap());
    assert!(column_exists(&conn, "send_cancellations", "bound").unwrap());
    assert!(column_exists(&conn, "send_cancellation_capabilities", "producer_sequence").unwrap());
}

#[test]
fn v25_migration_adds_null_status_timestamps_without_backfill() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE send_status(command_id TEXT NOT NULL, producer_device_id TEXT NOT NULL, producer_sequence INTEGER NOT NULL, state TEXT NOT NULL, PRIMARY KEY(command_id, producer_device_id)); \
             INSERT INTO send_status VALUES('command','device',1,'sent');",
        )
        .unwrap();

    conn.execute_batch(MIGRATION_26).unwrap();
    let timestamp: Option<i64> = conn
        .query_row("SELECT status_at_ms FROM send_status", [], |row| row.get(0))
        .unwrap();
    assert_eq!(timestamp, None);
}

#[test]
fn database_key_must_be_exactly_32_bytes() {
    assert!(matches!(
        DatabaseKey::new(&[7; 31]),
        Err(Error::InvalidDatabaseKey)
    ));
    assert!(matches!(
        DatabaseKey::new(&[7; 33]),
        Err(Error::InvalidDatabaseKey)
    ));
    assert!(matches!(
        DatabaseKey::new(&[]),
        Err(Error::InvalidDatabaseKey)
    ));
    assert!(DatabaseKey::new(&[7; 32]).is_ok());
}

#[test]
fn eviction_keeps_available_ciphertext_when_metadata_transaction_fails() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("client.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[8; 32]).unwrap(),
    )
    .unwrap();
    let attachment_id = AttachmentId::new();
    let message_id = MessageId::new();
    let path;
    {
        let guard = client.lock().unwrap();
        guard.conn.execute(
                "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES(?,?,?,?,?,?,?,?,?,?)",
                params![attachment_id.to_string(), AttachmentState::Available.code(), "image/jpeg", "received.jpg", 1_i64, 1_i64, "hash", STREAM_VERSION, vec![0_u8; 32], uuid::Uuid::new_v4().to_string()],
            ).unwrap();
        path = media::cipher_path(&guard.media_dir, attachment_id);
        std::fs::write(&path, b"ciphertext").unwrap();
        guard
                .conn
                .execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,?)",
                    params![message_id.to_string(), ConversationId::new().to_string(), DeviceId::new().to_string(), 1_i64, "{}", 0_i64],
                )
                .unwrap();
        guard
                .conn
                .execute(
                    "INSERT INTO message_media_meta(message_id,attachment_id,width,height,duration_ms,thumbnail_attachment_id) VALUES(?,?,?,?,?,NULL)",
                    params![message_id.to_string(), attachment_id.to_string(), 1_i64, 1_i64, Option::<i64>::None],
                )
                .unwrap();
        guard
            .conn
            .execute_batch("DROP TABLE attachment_demand")
            .unwrap();
    }

    assert!(matches!(
        client.evict_attachment_ciphertext(attachment_id),
        Err(Error::Database)
    ));
    assert!(path.exists());
    assert_eq!(
        client.attachment_info(attachment_id).unwrap().state,
        AttachmentState::Available
    );
}

#[test]
fn version_27_database_upgrades_mms_rows_and_cache_inventory_idempotently() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("v27.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = [27; 32];
    let acquisition_id = "acquisition";
    let attachment_id = AttachmentId::new();
    let conversation_id = ConversationId::new();
    let message_id = MessageId::new();
    {
        let conn = Connection::open(&config.database_path).unwrap();
        apply_database_key(&conn, &DatabaseKey::new(&key).unwrap()).unwrap();
        conn.execute_batch("CREATE TABLE schema_meta(version INTEGER NOT NULL); INSERT INTO schema_meta VALUES(27);")
                .unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        for migration in [
            MIGRATION_5,
            MIGRATION_6,
            MIGRATION_7,
            MIGRATION_8,
            MIGRATION_9,
            MIGRATION_10,
            MIGRATION_11,
            MIGRATION_13,
            MIGRATION_14,
            MIGRATION_15,
            MIGRATION_16,
            MIGRATION_17,
            MIGRATION_18,
            MIGRATION_19,
            MIGRATION_20,
            MIGRATION_21,
            MIGRATION_22,
            MIGRATION_23,
            MIGRATION_24,
            MIGRATION_25,
            MIGRATION_26,
            MIGRATION_27,
        ] {
            conn.execute_batch(migration).unwrap();
        }
        mms_backfill::initialize(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE mms_provider_identity_conflicts(
                   source_generation TEXT NOT NULL,
                   subscription_id TEXT NOT NULL,
                   provider_message_id TEXT NOT NULL,
                   direction TEXT NOT NULL,
                   reason TEXT NOT NULL,
                   PRIMARY KEY(source_generation,subscription_id,provider_message_id,direction)
                 );",
        )
        .unwrap();
        conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen,actual_sent_at_ms,sort_at_ms) VALUES(?,?,?,?,?,?,?,?)",
                params![message_id.to_string(), conversation_id.to_string(), DeviceId::new().to_string(), 42_i64, "{}", 0_i64, 1_i64, 1_i64],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES(?,?,?,?,?,?,?,?,?,?)",
                params![attachment_id.to_string(), AttachmentState::Available.code(), "image/jpeg", "received.jpg", 10_i64, 10_i64, "hash", STREAM_VERSION, vec![0_u8; 32], "remote"],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO mms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,direction,conversation_id,input,state,reason,message_id,source_sequence,local_order) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                params![acquisition_id, "generation", "subscription", "provider", "incoming", conversation_id.to_string(), "{}", "pending", Option::<String>::None, message_id.to_string(), 42_i64, 1_i64],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO mms_acquisition_parts(acquisition_id,provider_part_id,attachment_id,position,width,height,duration_ms,thumbnail_attachment_id) VALUES(?,?,?,?,?,?,?,NULL)",
                params![acquisition_id, "part", attachment_id.to_string(), 0_i64, 640_i64, 480_i64, 1_000_i64],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO mms_provider_identity_conflicts(source_generation,subscription_id,provider_message_id,direction,reason) VALUES(?,?,?,?,?)",
                params!["generation", "subscription", "legacy-conflict", "incoming", "legacy"],
            )
            .unwrap();
    }

    let client = Client::open(config.clone(), DatabaseKey::new(&key).unwrap()).unwrap();
    assert_eq!(
        client
            .mms_backfill_status("generation", "subscription")
            .unwrap()
            .quarantined_count,
        1
    );
    {
        let store = client.lock().unwrap();
        let preserved: (String, String, String, i64, i64, i64, i64, String, i64) = store
                .conn
                .query_row(
                    "SELECT source_instance_id,message_id,conversation_id,source_sequence,local_order,width,height,preview_state,metadata_recorded FROM mms_acquisitions JOIN mms_acquisition_parts USING(acquisition_id) WHERE acquisition_id=?",
                    [acquisition_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)),
                )
                .unwrap();
        assert_eq!(
            preserved,
            (
                "".into(),
                message_id.to_string(),
                conversation_id.to_string(),
                42,
                1,
                640,
                480,
                "pending".into(),
                0
            )
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM media_cache_entries WHERE attachment_id=?",
                    [attachment_id.to_string()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
                store.conn.query_row("SELECT COUNT(*) FROM mms_provider_identity_quarantines WHERE provider_message_id='legacy-conflict'", [], |row| row.get::<_, i64>(0)).unwrap(),
                1
            );
        assert_eq!(
                store.conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='mms_provider_identity_conflicts'", [], |row| row.get::<_, i64>(0)).unwrap(),
                0
            );
        assert_eq!(
            store
                .conn
                .query_row("SELECT version FROM schema_meta", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
    }
    drop(client);

    let reopened = Client::open(config, DatabaseKey::new(&key).unwrap()).unwrap();
    let store = reopened.lock().unwrap();
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT source_instance_id FROM mms_acquisitions WHERE acquisition_id=?",
                [acquisition_id],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        ""
    );
    assert_eq!(
            store.conn.query_row("SELECT preview_state,metadata_recorded FROM mms_acquisition_parts WHERE acquisition_id=?", [acquisition_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))).unwrap(),
            ("pending".into(), 0)
        );
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM media_cache_entries WHERE attachment_id=?",
                [attachment_id.to_string()],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn version_30_remote_pause_seeds_independent_capacity_and_survives_reopen() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("v30-remote.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[30; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    client
        .plan_mms_backfill_scans("generation", "subscription", "1")
        .unwrap();
    client
        .report_mms_backfill_vault_quota_exceeded("generation", "subscription")
        .unwrap();
    {
        let store = client.lock().unwrap();
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute_batch(
                "DROP TABLE mms_backfill_remote_capacity;
                     UPDATE schema_meta SET version=30;",
            )
            .unwrap();
    }
    drop(client);

    for _ in 0..2 {
        let reopened = Client::open(config.clone(), key()).unwrap();
        let plans = reopened
            .plan_mms_backfill_scans("generation", "subscription", "1")
            .unwrap();
        let live = plans
            .iter()
            .find(|plan| plan.phase == MmsBackfillPhase::Live)
            .unwrap();
        let history = plans
            .iter()
            .find(|plan| plan.phase == MmsBackfillPhase::History)
            .unwrap();
        assert_eq!(live.pause, Some(MmsBackfillPause::RemoteStorage));
        assert!(!live.paused);
        assert_eq!(history.pause, Some(MmsBackfillPause::RemoteStorage));
        assert!(history.paused);
        drop(reopened);
    }
}

#[test]
fn reopen_cleans_legacy_blocked_parts_and_preserves_draft_reference() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("blocked-parts.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[31; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    let input = MmsAcquisitionInput {
        source: MmsSource {
            source_generation: "generation".into(),
            subscription_id: "subscription".into(),
            provider_message_id: "1".into(),
            provider_thread_id: None,
        },
        direction: Direction::Incoming,
        sender_address: Some("+15555550100".into()),
        recipients: Vec::new(),
        subject: None,
        body: "blocked".into(),
        imported: false,
        observed_at_ms: 1,
        provider_read: None,
        transaction_id: None,
    };
    let acquisition = client.begin_mms_acquisition(input).unwrap();
    let original_path = directory.path().join("original.png");
    let thumbnail_path = directory.path().join("thumbnail.png");
    std::fs::write(&original_path, b"original").unwrap();
    std::fs::write(&thumbnail_path, b"thumbnail").unwrap();
    let original = client
        .prepare_attachment(&original_path, "image/png", "original.png")
        .unwrap()
        .attachment_id;
    let thumbnail = client
        .prepare_attachment(&thumbnail_path, "image/png", "thumbnail.png")
        .unwrap()
        .attachment_id;
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part", original)
        .unwrap();
    client
        .set_mms_acquisition_part_metadata(
            &acquisition.acquisition_id,
            "part",
            None,
            None,
            None,
            Some(thumbnail),
        )
        .unwrap();
    {
        let store = client.lock().unwrap();
        store
                .conn
                .execute(
                    "UPDATE mms_acquisitions SET state='blocked',reason='legacy blocked' WHERE acquisition_id=?",
                    [&acquisition.acquisition_id],
                )
                .unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO compose_drafts(draft_id,conversation_id,text,recipients,attachment_ids,route,revision) VALUES(?,?,?,?,?,NULL,0)",
                    params![
                        DraftId::new().to_string(),
                        ConversationId::new().to_string(),
                        "",
                        "[]",
                        json(&vec![original]).unwrap(),
                    ],
                )
                .unwrap();
    }
    drop(client);

    let reopened = Client::open(config, key()).unwrap();
    assert!(
        reopened
            .mms_acquisition_parts(&acquisition.acquisition_id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(reopened.mms_pending_media_bytes().unwrap(), 0);
    assert!(reopened.attachment_info(original).is_ok());
    assert_eq!(reopened.attachment_info(thumbnail), Err(Error::NotFound));
    let blocked = reopened
        .mms_acquisitions(10)
        .unwrap()
        .into_iter()
        .find(|row| row.acquisition_id == acquisition.acquisition_id)
        .unwrap();
    assert_eq!(blocked.state, MmsAcquisitionState::Blocked);
    assert_eq!(blocked.reason.as_deref(), Some("legacy blocked"));
}

#[test]
fn sync_work_status_is_read_only_and_idle_for_a_new_locked_store() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("client.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[7; 32]).unwrap(),
    )
    .unwrap();
    assert_eq!(
        client.sync_work_status().unwrap(),
        SyncWorkStatus {
            pending_seal: false,
            pending_apply: false,
            pending_snapshot: false,
        }
    );
}

#[test]
fn send_state_codes_round_trip_and_reject_unknown() {
    use SendState::*;
    for state in [
        QueuedLocal,
        AcceptedServer,
        PersistedGateway,
        AttemptRecorded,
        SubmittedToOs,
        Sent,
        Delivered,
        FailedBeforeSubmission,
        FailedConfirmed,
        OutcomeUnknown,
    ] {
        assert_eq!(decode_state(state_code(state)), Ok(state));
    }
    assert_eq!(decode_state("attempted"), Err(Error::Database));
}

#[test]
fn recipientless_draft_is_atomic_and_discard_is_cas_safe() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("client.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[42; 32]).unwrap(),
    )
    .unwrap();
    let first = client.recipientless_compose_draft().unwrap();
    assert_eq!(
        client.recipientless_compose_draft().unwrap().draft_id,
        first.draft_id
    );
    let recipient_edit = client
        .save_compose_draft(
            first.draft_id,
            0,
            ComposeDraftUpdate {
                group_name: None,
                recipients: vec!["(415) 555-2671".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(recipient_edit.draft_id, first.draft_id);
    assert_eq!(recipient_edit.conversation_id, first.conversation_id);
    let cleared = client
        .save_compose_draft(
            first.draft_id,
            recipient_edit.revision,
            ComposeDraftUpdate::default(),
        )
        .unwrap();
    assert!(matches!(
        client.discard_compose_draft(first.draft_id, 1),
        Err(Error::StaleDraft { .. })
    ));
    client
        .discard_compose_draft(first.draft_id, cleared.revision)
        .unwrap();
    client
        .discard_compose_draft(first.draft_id, cleared.revision)
        .unwrap();
    assert!(client.compose_draft(first.draft_id).unwrap().is_none());
}

#[test]
fn recipient_commit_moves_to_known_history_and_late_save_cannot_append() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("client.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[43; 32]).unwrap(),
    )
    .unwrap();
    let captured = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("one".into()),
            imported: false,
        })
        .unwrap();
    let source = client.recipientless_compose_draft().unwrap();
    // Rows created before the intent column was introduced have this default.
    client
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE compose_drafts SET draft_only=0 WHERE draft_id=?",
            params![source.draft_id.to_string()],
        )
        .unwrap();
    let moved = client
        .save_compose_draft(
            source.draft_id,
            0,
            ComposeDraftUpdate {
                group_name: None,
                text: "new text".into(),
                recipients: vec!["(415) 555-2671".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(moved.conversation_id, captured.conversation_id);
    assert_eq!(moved.text, "new text");
    assert!(client.compose_draft_is_new(moved.draft_id).unwrap());
    let reply_conversation = ConversationId::new();
    client
        .capture_incoming(IncomingSms {
            conversation_id: Some(reply_conversation),
            sender_address: "+15555550101".into(),
            body: "reply".into(),
            provider_message_id: Some("two".into()),
            imported: false,
        })
        .unwrap();
    let reply = client
        .create_compose_draft(Some(reply_conversation))
        .unwrap();
    assert!(!client.compose_draft_is_new(reply.draft_id).unwrap());
    let forked = client
        .save_compose_draft(
            moved.draft_id,
            moved.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "group text".into(),
                recipients: vec!["(415) 555-2671".into(), "+14155552672".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_ne!(forked.conversation_id, captured.conversation_id);
    assert_eq!(client.messages(captured.conversation_id).unwrap().len(), 1);
    assert!(matches!(
        client.save_compose_draft(source.draft_id, 0, ComposeDraftUpdate::default()),
        Err(Error::DraftMoved { conversation_id, .. }) if conversation_id == forked.conversation_id
    ));
    assert_eq!(
        client
            .compose_draft_source_conversation(source.draft_id)
            .unwrap(),
        Some(source.conversation_id)
    );
    assert_eq!(
        client
            .compose_draft_redirect(source.draft_id)
            .unwrap()
            .unwrap()
            .draft_id,
        forked.draft_id
    );
}

#[test]
fn canonical_address_keeps_short_codes_exact() {
    assert_eq!(
        canonical_address("(415) 555-2671", Some("US")),
        "+14155552671"
    );
    assert_eq!(canonical_address("40404", Some("US")), "40404");
}

#[test]
fn repeated_history_moves_flatten_old_draft_redirects() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("client.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[44; 32]).unwrap(),
    )
    .unwrap();
    let addresses = [
        "+14155552671",
        "+14155552672",
        "+14155552673",
        "+14155552674",
        "+14155552675",
        "+14155552676",
        "+14155552677",
        "+14155552678",
        "+14155552679",
        "+14155552680",
    ];
    let mut histories = Vec::new();
    for (index, address) in addresses.iter().enumerate() {
        let conversation = ConversationId::new();
        client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: (*address).into(),
                body: "history".into(),
                provider_message_id: Some(format!("history-{index}")),
                imported: false,
            })
            .unwrap();
        histories.push(conversation);
    }
    let original = client.recipientless_compose_draft().unwrap();
    let mut current = original.clone();
    for (address, conversation) in addresses.iter().zip(histories.iter()) {
        current = client
            .save_compose_draft(
                current.draft_id,
                current.revision,
                ComposeDraftUpdate {
                    group_name: None,
                    recipients: vec![(*address).into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(current.conversation_id, *conversation);
    }
    assert_eq!(
        client
            .compose_draft_redirect(original.draft_id)
            .unwrap()
            .unwrap()
            .draft_id,
        current.draft_id
    );
}

#[test]
fn version_4_database_is_upgraded_without_losing_data() {
    let dir = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: dir.path().join("v4.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let conversation = ConversationId::new();
    {
        let conn = Connection::open(&config.database_path).unwrap();
        apply_database_key(&conn, &DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        conn.execute_batch(
                "CREATE TABLE schema_meta(version INTEGER NOT NULL); INSERT INTO schema_meta VALUES(4);",
            )
            .unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO drafts(conversation_id,content,revision) VALUES(?,'kept',3)",
            params![conversation.to_string()],
        )
        .unwrap();
        conn.execute(
                "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload) VALUES('c',1,'s','{}')",
                [],
            )
            .unwrap();
    }
    let client = Client::open(config, DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
    assert_eq!(client.draft(conversation).unwrap().unwrap().revision, 3);
    assert!(client.compose_drafts().unwrap().is_empty());
    let s = client.lock().unwrap();
    let version: i64 = s
        .conn
        .query_row("SELECT version FROM schema_meta", [], |r| r.get(0))
        .unwrap();
    let retired: i64 = s
        .conn
        .query_row(
            "SELECT retired FROM command_ledger WHERE command_id='c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let attachments: i64 = s
        .conn
        .query_row("SELECT COUNT(*) FROM attachments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(attachments, 0, "migration 6 table exists");
    let historical: i64 = s
        .conn
        .query_row(
            "SELECT historical FROM command_ledger WHERE command_id='c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        historical, 0,
        "migration 7 keeps live ledger rows executable"
    );
    assert_eq!((version, retired), (SCHEMA_VERSION, 0));
}

#[test]
fn version_8_database_adds_notification_tables_without_resetting_state() {
    let dir = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: dir.path().join("v8.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    {
        let conn = Connection::open(&config.database_path).unwrap();
        apply_database_key(&conn, &DatabaseKey::new(&[8; 32]).unwrap()).unwrap();
        conn.execute_batch("CREATE TABLE schema_meta(version INTEGER NOT NULL); INSERT INTO schema_meta VALUES(8);").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(MIGRATION_5).unwrap();
        conn.execute_batch(MIGRATION_6).unwrap();
        conn.execute_batch(MIGRATION_7).unwrap();
        conn.execute_batch(MIGRATION_8).unwrap();
        conn.execute(
            "INSERT INTO drafts(conversation_id,content,revision) VALUES(?,'kept',1)",
            params![ConversationId::new().to_string()],
        )
        .unwrap();
    }
    let client = Client::open(config, DatabaseKey::new(&[8; 32]).unwrap()).unwrap();
    let store = client.lock().unwrap();
    assert_eq!(
        store
            .conn
            .query_row("SELECT version FROM schema_meta", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    assert_eq!(
        store
            .conn
            .query_row("SELECT COUNT(*) FROM notifications", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn version_33_database_adds_ordered_pending_sms_index() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("v33.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[33; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    {
        let store = client.lock().unwrap();
        for (index, definition) in [
            (
                "sms_acquisitions_reserved_sequence",
                "CREATE INDEX sms_acquisitions_reserved_sequence ON sms_acquisitions(conversation_id,source_sequence) WHERE state!='complete'",
            ),
            (
                "outbox_unsealed_priority",
                "CREATE INDEX outbox_unsealed_priority ON outbox(priority,seq) WHERE state='unsealed'",
            ),
            (
                "outbox_queued_priority",
                "CREATE INDEX outbox_queued_priority ON outbox(priority,seq) WHERE state='queued'",
            ),
        ] {
            let actual: String = store
                .conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='index' AND name=?",
                    [index],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(actual, definition);
        }
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute_batch(
                "DROP INDEX sms_acquisitions_pending_order;
                     UPDATE schema_meta SET version=33;",
            )
            .unwrap();
    }
    drop(client);

    let client = Client::open(config, key()).unwrap();
    let store = client.lock().unwrap();
    let version: i64 = store
        .conn
        .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
        .unwrap();
    let index_exists: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='sms_acquisitions_pending_order')",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert!(index_exists);
}

#[test]
fn current_schema_reopen_adds_battery_lookup_indexes() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("battery-indexes.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[35; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute_batch(
                "DROP INDEX sms_acquisitions_reserved_sequence;
                  DROP INDEX outbox_unsealed_priority;
                  DROP INDEX outbox_queued_priority;",
            )
            .unwrap();
    }
    drop(client);

    let reopened = Client::open(config.clone(), key()).unwrap();
    let store = reopened.lock().unwrap();
    for index in [
        "sms_acquisitions_reserved_sequence",
        "outbox_unsealed_priority",
        "outbox_queued_priority",
    ] {
        let exists: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?)",
                [index],
                |row| row.get(0),
            )
            .unwrap();
        assert!(exists, "missing {index}");
    }
    assert_eq!(
        store
            .conn
            .query_row("SELECT version FROM schema_meta", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION,
    );
    drop(store);
    drop(reopened);
    let reopened_again = Client::open(config, key()).unwrap();
    let store = reopened_again.lock().unwrap();
    assert_eq!(
            store.conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('sms_acquisitions_reserved_sequence','outbox_unsealed_priority','outbox_queued_priority')", [], |row| row.get::<_, i64>(0)).unwrap(),
            3,
        );
}

#[test]
fn battery_lookup_indexes_use_the_hot_query_plans() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("battery-query-plans.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let client = Client::open(config.clone(), DatabaseKey::new(&[36; 32]).unwrap()).unwrap();
    let store = client.lock().unwrap();
    let conversation = ConversationId::new();
    let device = config.device_id;
    let plan = |sql: &str, values: &[&dyn rusqlite::ToSql]| {
        store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(values, |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    };
    assert!(
        plan(
            NEXT_SOURCE_SEQUENCE_SQL,
            &[&conversation.to_string(), &device.to_string()]
        )
        .contains("sms_acquisitions_reserved_sequence")
    );
    let seal_plan = plan(SEAL_PENDING_SQL, &[&i64::MIN, &i64::MIN, &0_i64]);
    assert!(seal_plan.contains("outbox_unsealed_priority"));
    for table in ["oa", "p", "alias", "a"] {
        assert!(
            !seal_plan.contains(&format!("SCAN {table}")),
            "seal metadata lookup must stay indexed: {seal_plan}"
        );
    }
    assert!(plan(&queued_outbox_sql(), &[&1_i64]).contains("outbox_queued_priority"));

    let mut statement = store.conn.prepare(SEAL_PENDING_SQL).unwrap();
    statement
        .query_map([i64::MIN, i64::MIN, 0_i64], |_| Ok(()))
        .unwrap()
        .for_each(Result::unwrap);
    assert!(statement.get_status(StatementStatus::VmStep) > 0);
}

#[test]
fn seal_pending_skips_held_mms_and_photo_rows_before_sealing_ready_work() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("seal-held-page.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let client = Client::open(config, DatabaseKey::new(&[42; 32]).unwrap()).unwrap();
    let profile = KeyProfile::new(client.lock().unwrap().config.vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let mut store = client.lock().unwrap();
    let (conn, ctx) = store.parts();
    let held_media = AttachmentId::new();
    let held_media_id = held_media.to_string();
    conn
            .execute(
                "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES(?,'pending_upload','text/plain','held',0,0,'digest',1,X'00',NULL),('pending-photo','pending_upload','image/jpeg','photo',1,1,'digest',1,X'00',NULL),('ready-photo','uploaded','image/jpeg','ready',1,1,'digest',1,X'00','remote')",
                [&held_media_id],
            )
            .unwrap();
    let media_payload = |attachment_id| PrivatePayload::MmsMessage {
        message: MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: ConversationId::new(),
                source_sequence: SourceSequence(1),
                attachments: vec![AttachmentReference {
                    attachment_id,
                    pending: false,
                }],
            },
            source_device_id: ctx.device_id,
            provider_message_id: None,
            sender_address: Some("+15555550100".into()),
            recipients: vec!["+15555550101".into()],
            subject: None,
            body: String::new(),
            transport: Transport::Mms,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        },
        media: Vec::new(),
        media_meta: Vec::new(),
    };
    let mut held_sequences = Vec::new();
    for _ in 0..MAX_SEAL_BATCH {
        let payload = media_payload(held_media);
        let (envelope_id, sequence) = insert_outbox(
            conn,
            EnvelopePurpose::Event,
            None,
            None,
            &serde_json::to_vec(&payload).unwrap(),
            None,
            None,
            1,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO outbox_attachments(envelope_id,attachment_id) VALUES(?,?)",
            params![envelope_id.to_string(), &held_media_id],
        )
        .unwrap();
        held_sequences.push(to_i64(sequence).unwrap());
    }
    let photo_payload = PrivatePayload::ContactUpserted {
        book: serde_json::json!({"id": "book"}),
        contact: serde_json::json!({"photo": {"attachment_id": "legacy-photo"}}),
    };
    let (_, photo_sequence) = insert_outbox(
        conn,
        EnvelopePurpose::Event,
        None,
        None,
        &serde_json::to_vec(&photo_payload).unwrap(),
        None,
        None,
        2,
    )
    .unwrap();
    let photo_sequence = to_i64(photo_sequence).unwrap();
    conn.execute(
        "INSERT INTO contact_photo_aliases(old_id,new_id) VALUES('legacy-photo','pending-photo')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO outbox_contact_photos(outbox_sequence,attachment_id) VALUES(?,'legacy-photo')",
        [photo_sequence],
    )
    .unwrap();
    held_sequences.push(photo_sequence);
    let (_, ready_sequence) = insert_outbox(
        conn,
        EnvelopePurpose::Event,
        None,
        None,
        &serde_json::to_vec(&PrivatePayload::ReadState {
            message_id: MessageId::new(),
        })
        .unwrap(),
        None,
        None,
        1,
    )
    .unwrap();
    let ready_sequence = to_i64(ready_sequence).unwrap();
    let held_before: Vec<Vec<u8>> = held_sequences
        .iter()
        .map(|sequence| {
            conn.query_row("SELECT plain FROM outbox WHERE seq=?", [sequence], |row| {
                row.get(0)
            })
            .unwrap()
        })
        .collect();
    let sealable: Vec<i64> = conn
        .prepare(SEAL_PENDING_SQL)
        .unwrap()
        .query_map(params![i64::MIN, i64::MIN, 0_i64], |row| row.get(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(sealable, vec![ready_sequence]);
    assert_eq!(seal_pending(conn, &ctx, 1).unwrap(), 1);
    let held_after: Vec<Vec<u8>> = held_sequences
        .iter()
        .map(|sequence| {
            conn.query_row("SELECT plain FROM outbox WHERE seq=?", [sequence], |row| {
                row.get(0)
            })
            .unwrap()
        })
        .collect();
    assert_eq!(held_after, held_before);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM outbox WHERE state='unsealed'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        held_sequences.len() as i64
    );
    assert_eq!(
        conn.query_row(
            "SELECT state FROM outbox WHERE seq=?",
            [ready_sequence],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "queued"
    );
    let ready_alias_sequence = ready_sequence + 1;
    conn.execute(
            "INSERT INTO outbox(seq,envelope_id,purpose,state,plain,priority) VALUES(?,'ready-alias','event','unsealed',X'00',2)",
            [ready_alias_sequence],
        )
        .unwrap();
    conn.execute(
            "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES('ready-legacy','pending_upload','image/jpeg','legacy',1,1,'digest',1,X'00',NULL)",
            [],
        )
        .unwrap();
    conn.execute(
        "INSERT INTO contact_photo_aliases(old_id,new_id) VALUES('ready-legacy','ready-photo')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO outbox_contact_photos(outbox_sequence,attachment_id) VALUES(?,'ready-legacy')",
        [ready_alias_sequence],
    )
    .unwrap();
    let sealable: Vec<i64> = conn
        .prepare(SEAL_PENDING_SQL)
        .unwrap()
        .query_map(params![i64::MIN, i64::MIN, 0_i64], |row| row.get(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        !sealable.contains(&photo_sequence),
        "a held legacy contact photo must stay out of the sealable page"
    );
    assert!(
        sealable.contains(&ready_alias_sequence),
        "a ready effective alias must reach the authoritative resolver"
    );
}

#[test]
fn contact_scan_barrier_includes_legacy_priority_four_contact_rows() {
    let directory = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("legacy-contact-barrier.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[43; 32]).unwrap(),
    )
    .unwrap();
    let store = client.lock().unwrap();
    let payload = PrivatePayload::ContactUpserted {
        book: json!({"id": "legacy-book"}),
        contact: json!({"id": "contact"}),
    };
    store
            .conn
            .execute(
                "INSERT INTO outbox(seq,envelope_id,purpose,state,plain,priority) VALUES(10,'legacy-contact','event','unsealed',?,4)",
                [serde_json::to_vec(&payload).unwrap()],
            )
            .unwrap();
    assert!(
        contact_scan_result_has_earlier_book_event(
            &store.conn,
            11,
            &json!({"book_id": "legacy-book"}),
        )
        .unwrap()
    );
}

#[test]
fn queued_outbox_orders_static_priority_without_scanning_ineligible_rows() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("priority.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let client = Client::open(config, DatabaseKey::new(&[39; 32]).unwrap()).unwrap();
    let store = client.lock().unwrap();
    for (seq, priority) in [(1, 3), (2, 1), (3, 2), (4, 0)] {
        store.conn.execute(
                "INSERT INTO outbox(seq,envelope_id,purpose,state,priority,wire) VALUES(?,?, 'event','queued',?,?)",
                params![seq, format!("priority-{seq}"), priority, vec![seq as u8]],
            ).unwrap();
    }
    store.conn.execute(
            "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key) VALUES('held','pending_upload','text/plain','held',0,0,'digest',1,X'00')",
            [],
        ).unwrap();
    store.conn.execute(
            "INSERT INTO outbox(seq,envelope_id,purpose,state,priority) VALUES(5,'held-priority','event','queued',0)",
            [],
        ).unwrap();
    store.conn.execute(
            "INSERT INTO outbox_attachments(envelope_id,attachment_id) VALUES('held-priority','held')",
            [],
        ).unwrap();
    store.conn.execute_batch(
            "INSERT INTO outbox(seq,envelope_id,purpose,state,priority,wire) VALUES
                (6,'blocked-priority','event','queued',0,X'06'),
                (7,'removed-priority','event','queued',0,X'07');
             INSERT INTO attachment_retention_requirements(envelope_id,attachment_id,kind)
                VALUES('blocked-priority','blocked','message_history');
             INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key)
                VALUES('removed','uploaded','text/plain','removed',0,0,'digest',1,X'00');
             INSERT INTO outbox_attachments(envelope_id,attachment_id) VALUES('removed-priority','removed');
             INSERT INTO attachment_remote_state(attachment_id,removed_by_storage_policy) VALUES('removed',1);",
        ).unwrap();
    let rows: Vec<Vec<u8>> = store
        .conn
        .prepare(&queued_outbox_sql())
        .unwrap()
        .query_map([10], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, vec![vec![4], vec![2], vec![3], vec![1]]);
    let plan: Vec<String> = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {}", queued_outbox_sql()))
        .unwrap()
        .query_map([10], |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("outbox_queued_priority")),
        "{plan:?}"
    );
}

#[test]
fn version_35_backlog_upgrade_preserves_bytes_and_orders_commands_and_live_first() {
    const BACKLOG: i64 = 2_000;
    type OutboxRow = (
        i64,
        String,
        Option<String>,
        String,
        String,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
    );
    let outbox_rows = |conn: &Connection| -> Vec<OutboxRow> {
        conn.prepare(
            "SELECT seq,envelope_id,command_id,purpose,state,plain,wire FROM outbox ORDER BY seq",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    };
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("v35-priority.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[40; 32]).unwrap();
    let old_command = CommandId::new().to_string();
    let old_unsealed_command = CommandId::new().to_string();
    let before = {
        let client = Client::open(config.clone(), key()).unwrap();
        let mut store = client.lock().unwrap();
        // Recreate the baseline-35 shape: no priority column and no history seed column.
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute_batch(
                "DROP INDEX outbox_unsealed_priority;
                     DROP INDEX outbox_queued_priority;
                     ALTER TABLE outbox DROP COLUMN priority;
                     ALTER TABLE sms_scan_checkpoints DROP COLUMN history_seed_remaining;
                     CREATE INDEX outbox_unsealed_order ON outbox(seq) WHERE state='unsealed';
                     CREATE INDEX outbox_queued_order ON outbox(seq) WHERE state='queued';
                     UPDATE schema_meta SET version=35;",
            )
            .unwrap();
        {
            let tx = store.conn.transaction().unwrap();
            tx.execute(
                    "INSERT INTO outbox(seq,envelope_id,command_id,purpose,state,plain,wire) VALUES(1,'old-command-queued',?,'command','queued',NULL,X'0102')",
                    [&old_command],
                )
                .unwrap();
            tx.execute(
                    "INSERT INTO outbox(seq,envelope_id,purpose,state,plain,wire) VALUES(2,'legacy-event-queued','event','queued',NULL,X'0304')",
                    [],
                )
                .unwrap();
            tx.execute(
                    "INSERT INTO outbox(seq,envelope_id,command_id,purpose,state,plain,wire) VALUES(3,'old-command-unsealed',?,'command','unsealed',X'0506',NULL)",
                    [&old_unsealed_command],
                )
                .unwrap();
            for sequence in 100..100 + BACKLOG {
                tx.execute(
                        "INSERT INTO outbox(seq,envelope_id,purpose,state,plain,wire) VALUES(?,?,'event','unsealed',X'07',NULL)",
                        params![sequence, format!("backlog-{sequence}")],
                    )
                    .unwrap();
            }
            tx.commit().unwrap();
        }
        let rows = outbox_rows(&store.conn);
        drop(store);
        rows
    };

    let client = Client::open(config.clone(), key()).unwrap();
    let mut store = client.lock().unwrap();
    assert_eq!(
        outbox_rows(&store.conn),
        before,
        "upgrade rewrote IDs or bytes"
    );
    let obsolete_indexes: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('outbox_unsealed_order','outbox_queued_order')",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(
        obsolete_indexes, 0,
        "obsolete queue indexes remain maintained"
    );
    let priorities: Vec<(i64, i64)> = store
        .conn
        .prepare("SELECT seq,priority FROM outbox WHERE seq<=3 ORDER BY seq")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(priorities, vec![(1, 0), (2, 4), (3, 0)]);
    let backlog: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE priority=4 AND seq>=100",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(backlog, BACKLOG);

    // New work after the upgrade: a command and a live message, both newer than the backlog.
    {
        let tx = store.conn.transaction().unwrap();
        tx.execute(
                "INSERT INTO outbox(seq,envelope_id,command_id,purpose,state,plain,priority) VALUES(9001,'new-command',?,'command','unsealed',X'08',0)",
                [CommandId::new().to_string()],
            )
            .unwrap();
        tx.execute(
                "INSERT INTO outbox(seq,envelope_id,purpose,state,plain,priority) VALUES(9000,'new-live','event','unsealed',X'09',1)",
                [],
            )
            .unwrap();
        tx.commit().unwrap();
    }
    let seal_head: Vec<i64> = {
        let mut statement = store.conn.prepare(SEAL_PENDING_SQL).unwrap();
        statement
            .query_map(params![i64::MIN, i64::MIN, 0_i64], |row| row.get(1))
            .unwrap()
            .take(4)
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        seal_head,
        vec![3, 9001, 9000, 100],
        "commands and live work must seal before the background backlog"
    );
    let seal_plan: String = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {SEAL_PENDING_SQL}"))
        .unwrap()
        .query_map(params![i64::MIN, i64::MIN, 0_i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    assert!(
        seal_plan.contains("outbox_unsealed_priority"),
        "{seal_plan}"
    );
    assert!(!seal_plan.contains("TEMP B-TREE"), "{seal_plan}");
    let seal_steps = {
        let mut statement = store.conn.prepare(SEAL_PENDING_SQL).unwrap();
        statement
            .query_row(params![i64::MIN, i64::MIN, 0_i64], |_| Ok(()))
            .unwrap();
        statement.get_status(StatementStatus::VmStep)
    };
    assert!(
        (1..=256).contains(&seal_steps),
        "first seal row VM steps must stay bounded: {seal_steps}"
    );

    let queued_sql = queued_outbox_sql();
    let queued_plan: String = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {queued_sql}"))
        .unwrap()
        .query_map([1_i64], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    assert!(
        queued_plan.contains("outbox_queued_priority"),
        "{queued_plan}"
    );
    assert!(!queued_plan.contains("TEMP B-TREE"), "{queued_plan}");
    let queued_wires: Vec<Vec<u8>> = {
        let mut statement = store.conn.prepare(&queued_sql).unwrap();
        statement
            .query_map([2_i64], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(queued_wires, vec![vec![1, 2], vec![3, 4]]);
    let queued_steps = {
        let mut statement = store.conn.prepare(&queued_sql).unwrap();
        statement.query_row([1_i64], |_| Ok(())).unwrap();
        statement.get_status(StatementStatus::VmStep)
    };
    assert!(
        (1..=256).contains(&queued_steps),
        "first queued row VM steps must stay bounded: {queued_steps}"
    );
    let version: i64 = store
        .conn
        .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
}

#[test]
fn battery_lookup_indexes_upgrade_and_future_version_guard_preserve_state() {
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("battery-version-guards.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[37; 32]).unwrap();
    let client = Client::open(config.clone(), key()).unwrap();
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute(
                "INSERT INTO drafts(conversation_id,content,revision) VALUES(?,'kept',1)",
                [ConversationId::new().to_string()],
            )
            .unwrap();
        // This mirrors the existing version-33 fixture: the schema is current except for
        // artifacts introduced by the simulated upgrade.
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute_batch(
                "DROP INDEX sms_acquisitions_reserved_sequence;
                  DROP INDEX outbox_unsealed_priority;
                  DROP INDEX outbox_queued_priority;
                 UPDATE schema_meta SET version=34;",
            )
            .unwrap();
    }
    drop(client);
    let upgraded = Client::open(config.clone(), key()).unwrap();
    {
        let store = upgraded.lock().unwrap();
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM drafts", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT version FROM schema_meta", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
    }
    drop(upgraded);

    let conn = Connection::open(&config.database_path).unwrap();
    apply_database_key(&conn, &key()).unwrap();
    conn.execute_batch(&format!(
        "DROP INDEX outbox_queued_priority; UPDATE schema_meta SET version={};",
        SCHEMA_VERSION + 1
    ))
    .unwrap();
    drop(conn);
    assert!(matches!(
        Client::open(config.clone(), key()),
        Err(Error::UnsupportedSchema)
    ));

    let conn = Connection::open(&config.database_path).unwrap();
    apply_database_key(&conn, &key()).unwrap();
    assert_eq!(
        conn.query_row("SELECT version FROM schema_meta", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION + 1
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM drafts", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let queued_index: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='outbox_queued_priority')",
            [],
            |row| row.get(0),
        ).unwrap();
    assert!(!queued_index);
}

#[test]
fn history_block_bounds_vm_steps_for_isolated_backlog() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe extern "C" fn count_step(context: *mut std::ffi::c_void) -> i32 {
        unsafe { &*(context as *const AtomicUsize) }.fetch_add(1, Ordering::Relaxed);
        0
    }

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("history-block-steps.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[38; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let mut store = client.lock().unwrap();
    let tx = store.conn.transaction().unwrap();
    for cursor in 1..=10_000_i64 {
        tx.execute("INSERT INTO journal(cursor,key_epoch,wire,status,reason,historical) VALUES(?,1,X'00','pending','snapshot_rcs_isolated',1)", [cursor]).unwrap();
    }
    set_meta(&tx, "receive_cursor", "10000").unwrap();
    set_meta(&tx, "processed_cursor", "0").unwrap();
    tx.commit().unwrap();
    let db = unsafe { store.conn.handle() };
    drop(store);
    let steps = AtomicUsize::new(0);
    unsafe {
        rusqlite::ffi::sqlite3_progress_handler(
            db,
            1,
            Some(count_step),
            &steps as *const _ as *mut _,
        );
    }
    let result = client.history_block();
    unsafe { rusqlite::ffi::sqlite3_progress_handler(db, 0, None, std::ptr::null_mut()) };
    assert_eq!(result.unwrap(), Some(HistoryBlock::Withheld));
    let steps = steps.load(Ordering::Relaxed);
    assert!(steps < 2_000, "isolated backlog used {steps} VM steps");
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute("UPDATE journal SET reason=NULL WHERE cursor=1", [])
            .unwrap();
    }
    let steps = AtomicUsize::new(0);
    unsafe {
        rusqlite::ffi::sqlite3_progress_handler(
            db,
            1,
            Some(count_step),
            &steps as *const _ as *mut _,
        );
    }
    let result = client.history_block();
    unsafe { rusqlite::ffi::sqlite3_progress_handler(db, 0, None, std::ptr::null_mut()) };
    assert_eq!(result.unwrap(), None);
    let steps = steps.load(Ordering::Relaxed);
    assert!(steps < 2_000, "ordinary frontier used {steps} VM steps");
}

#[test]
fn battery_lookup_indexes_bound_empty_active_lookup_vm_steps() {
    const COMPLETE_SMS: i64 = 100_000;
    const ACKNOWLEDGED_OUTBOX: i64 = 20_000;
    let directory = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("battery-vm-steps.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let client = Client::open(config.clone(), DatabaseKey::new(&[38; 32]).unwrap()).unwrap();
    let mut store = client.lock().unwrap();
    let conversation_id = ConversationId::new();
    let conversation = conversation_id.to_string();
    let device = config.device_id.to_string();
    {
        let tx = store.conn.transaction().unwrap();
        for sequence in 1..=COMPLETE_SMS {
            tx.execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                    params![format!("message-{sequence}"), conversation, device, sequence, "{}"],
                ).unwrap();
            tx.execute(
                    "INSERT INTO sms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,source_row_fingerprint,direction,conversation_id,input,state,message_id,source_sequence,local_order) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                    params![format!("acquisition-{sequence}"), "generation", "subscription", format!("provider-{sequence}"), format!("fingerprint-{sequence}"), "incoming", conversation, "{}", "complete", format!("message-{sequence}"), sequence, sequence],
                ).unwrap();
        }
        for sequence in 1..=ACKNOWLEDGED_OUTBOX {
            tx.execute(
                "INSERT INTO outbox(seq,envelope_id,purpose,state) VALUES(?,?,?,?)",
                params![
                    sequence,
                    format!("acknowledged-{sequence}"),
                    "event",
                    "acknowledged"
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }

    let vm_steps = |conn: &Connection, sql: &str, values: &[&dyn rusqlite::ToSql]| {
        let mut statement = conn.prepare(sql).unwrap();
        statement
            .query_map(values, |_| Ok(()))
            .unwrap()
            .for_each(Result::unwrap);
        statement.get_status(StatementStatus::VmStep)
    };
    let indexed_sms = vm_steps(
        &store.conn,
        NEXT_SOURCE_SEQUENCE_SQL,
        &[&conversation, &device],
    );
    let indexed_unsealed = vm_steps(
        &store.conn,
        SEAL_PENDING_SQL,
        &[&i64::MIN, &i64::MIN, &0_i64],
    );
    let queued_sql = queued_outbox_sql();
    let indexed_queued = vm_steps(&store.conn, &queued_sql, &[&1_i64]);
    for (query, steps) in [
        ("SMS", indexed_sms),
        ("unsealed", indexed_unsealed),
        ("queued", indexed_queued),
    ] {
        assert!(
            (1..=256).contains(&steps),
            "100k {query} indexed VM steps must stay bounded: {steps}"
        );
    }

    store
        .conn
        .execute_batch(
            "DROP INDEX sms_acquisitions_reserved_sequence;
              DROP INDEX outbox_unsealed_priority;
              DROP INDEX outbox_queued_priority;",
        )
        .unwrap();
    let unindexed_sms = vm_steps(
        &store.conn,
        NEXT_SOURCE_SEQUENCE_SQL,
        &[&conversation, &device],
    );
    let unindexed_unsealed = vm_steps(
        &store.conn,
        SEAL_PENDING_SQL,
        &[&i64::MIN, &i64::MIN, &0_i64],
    );
    let unindexed_queued = vm_steps(&store.conn, &queued_sql, &[&1_i64]);
    let index_build_started = Instant::now();
    store.conn.execute_batch(BATTERY_LOOKUP_INDEXES).unwrap();
    let index_build = index_build_started.elapsed();

    assert!(
        indexed_sms < unindexed_sms,
        "SMS indexed={indexed_sms}, unindexed={unindexed_sms}"
    );
    assert!(
        indexed_unsealed < unindexed_unsealed,
        "unsealed indexed={indexed_unsealed}, unindexed={unindexed_unsealed}"
    );
    assert!(
        indexed_queued < unindexed_queued,
        "queued indexed={indexed_queued}, unindexed={unindexed_queued}"
    );
    store.conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
            params!["other-device", conversation, DeviceId::new().to_string(), 1_000_000_i64, "{}"],
        ).unwrap();
    store.conn.execute(
            "INSERT INTO sms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,source_row_fingerprint,direction,conversation_id,input,state,message_id,source_sequence,local_order) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            params!["pending-sms", "generation", "subscription", "pending-sms", "pending-sms", "incoming", conversation, "{}", "pending", "pending-sms", 300_000_i64, 300_000_i64],
        ).unwrap();
    store.conn.execute(
            "INSERT INTO mms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,direction,conversation_id,input,state,message_id,source_sequence,local_order) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
            params!["pending-mms", "generation", "subscription", "pending-mms", "incoming", conversation, "{}", "pending", "pending-mms", 200_000_i64, 200_000_i64],
        ).unwrap();
    assert_eq!(
        next_source_sequence(&store.conn, conversation_id, config.device_id).unwrap(),
        SourceSequence(300_001),
    );
    eprintln!(
        "battery lookup 100k VM steps: sms {indexed_sms}/{unindexed_sms}, unsealed {indexed_unsealed}/{unindexed_unsealed}, queued {indexed_queued}/{unindexed_queued}; index build {index_build:?}"
    );
    drop(store);
    drop(client);
    let reopen_started = Instant::now();
    let reopened = Client::open(config, DatabaseKey::new(&[38; 32]).unwrap()).unwrap();
    let reopen = reopen_started.elapsed();
    drop(reopened);
    eprintln!("battery lookup 100k reopen {reopen:?}");
}

#[test]
fn install_rejects_missing_final_tag_or_trailing_data_even_with_matching_digest() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::TempDir::new().unwrap();
    let root = media::prepare_media_root(&dir.path().join("x.db")).unwrap();
    let key = FileKey::generate().unwrap();
    let id = AttachmentId::new();
    let aad = media::media_aad(VaultId::new(), id);
    let mut cipher = Vec::new();
    peppy_crypto::encrypt_stream(&[42u8; 100_000][..], &mut cipher, &key, &aad).unwrap();
    // The final frame is a 4-byte length plus a 17-byte empty TAG_FINAL frame.
    let without_final = cipher[..cipher.len() - 21].to_vec();
    let mut trailing = cipher.clone();
    trailing.push(0);
    for bad in [without_final, trailing] {
        let path = dir.path().join("download.bin");
        std::fs::write(&path, &bad).unwrap();
        let digest = media::hex(&Sha256::digest(&bad));
        let expected = media::Expected {
            ciphertext_bytes: bad.len() as u64,
            ciphertext_sha256: &digest,
            plaintext_bytes: 100_000,
        };
        let result = media::install_into_store(&root, id, &path, &expected, &key, &aad);
        assert_eq!(result, Err(Error::InvalidMedia));
        assert!(!media::cipher_path(&root, id).exists());
        for scratch in ["tmp", "plain"] {
            assert_eq!(std::fs::read_dir(root.join(scratch)).unwrap().count(), 0);
        }
    }
    let path = dir.path().join("genuine.bin");
    std::fs::write(&path, &cipher).unwrap();
    let digest = media::hex(&Sha256::digest(&cipher));
    let expected = |plaintext_bytes| media::Expected {
        ciphertext_bytes: cipher.len() as u64,
        ciphertext_sha256: &digest,
        plaintext_bytes,
    };
    // Authenticated plaintext length must match the decrypted byte count.
    assert_eq!(
        media::install_into_store(&root, id, &path, &expected(99_999), &key, &aad),
        Err(Error::InvalidMedia)
    );
    assert!(!media::cipher_path(&root, id).exists());
    media::install_into_store(&root, id, &path, &expected(100_000), &key, &aad).unwrap();
    let destination = media::cipher_path(&root, id);
    assert_eq!(std::fs::read(&destination).unwrap(), cipher);

    // A second (concurrent) installer never unlinks the verified object.
    #[cfg(unix)]
    let inode =
        |p: &std::path::Path| std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(p).unwrap());
    #[cfg(unix)]
    let first = inode(&destination);
    media::install_into_store(&root, id, &path, &expected(100_000), &key, &aad).unwrap();
    #[cfg(unix)]
    assert_eq!(inode(&destination), first);
    // A damaged leftover (not a verified object) is atomically replaced.
    std::fs::remove_file(&destination).unwrap();
    std::fs::write(&destination, b"damaged").unwrap();
    media::install_into_store(&root, id, &path, &expected(100_000), &key, &aad).unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), cipher);
    assert_eq!(std::fs::read_dir(root.join("tmp")).unwrap().count(), 0);
}

#[test]
fn plaintext_handle_survives_reopen_and_scratch_purge_spares_directories() {
    let dir = tempfile::TempDir::new().unwrap();
    let config = ClientConfig {
        database_path: dir.path().join("device.db"),
        vault_id: VaultId::new(),
        device_id: DeviceId::new(),
    };
    let open = || Client::open(config.clone(), DatabaseKey::new(&[3; 32]).unwrap()).unwrap();
    let client = open();
    let source = dir.path().join("photo.bin");
    std::fs::write(&source, b"pixels").unwrap();
    let info = client
        .prepare_attachment(&source, "image/png", "photo.png")
        .unwrap();
    let plain = client.open_native_plaintext(info.attachment_id).unwrap();
    let duplicate = open();
    drop((client, duplicate));
    let reopened = open(); // the live handle keeps the owner, so nothing is purged
    assert_eq!(std::fs::read(plain.path()).unwrap(), b"pixels");
    let scratch = plain.path().parent().unwrap().to_path_buf();
    drop(plain);
    drop(reopened);

    // Fresh owner: files and symlinks go (never link targets); directories stay; open works.
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"keep").unwrap();
    std::fs::create_dir(scratch.join("unexpected")).unwrap();
    std::fs::write(scratch.join("stale.bin"), b"old plaintext").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, scratch.join("link")).unwrap();
    let fresh = open();
    assert!(scratch.join("unexpected").is_dir());
    assert!(!scratch.join("stale.bin").exists());
    assert!(std::fs::symlink_metadata(scratch.join("link")).is_err());
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    assert_eq!(
        fresh.attachment_info(info.attachment_id).unwrap().state,
        AttachmentState::PendingUpload
    );
}

#[test]
fn authenticated_malformed_rcs_events_are_invalid_but_unknown_events_are_tolerated() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("d.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[5; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let mut store = client.lock().unwrap();
    let (_, ctx) = store.parts();
    for kind in [
        "rcs_message_status",
        "rcs_message_reported",
        "reaction_request",
        "reaction_result",
        "reaction_capability",
        "message_reactions",
        "contact_book_deleted",
        "contact_book_deleted_member",
        "notification_mark_read",
        "notification_dismissal_status",
        "future_unknown_event",
    ] {
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: DeviceId::new(),
            producer_sequence: SourceSequence(1),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        // Known RCS kinds require fields absent here. Encrypt raw JSON to exercise
        // receiver classification, without the producer's strict payload decoder.
        let plain = serde_json::to_vec(&serde_json::json!({ "kind": kind })).unwrap();
        envelope.ciphertext =
            seal_frame(&encrypt(&event_key, &envelope.aad_bytes().unwrap(), &plain).unwrap());
        let opened = open_payload(&ctx, &envelope);
        if kind == "future_unknown_event" {
            assert!(matches!(opened, Ok(Opened::UnknownEvent)), "{kind}");
        } else {
            assert!(
                matches!(opened, Err(QuarantineReason::InvalidPayload)),
                "{kind}"
            );
        }
    }
}

/// Apply-level MMS validation: authenticated payloads with inconsistent media are
/// quarantined and roll back, and an attachment ID cannot be rebound to new metadata.
#[test]
fn received_mms_media_validation_quarantines_and_rolls_back() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("d.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[5; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let producer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut sequence = 0;
    let mut message = |ids: &[AttachmentId]| {
        sequence += 1;
        MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: conversation,
                source_sequence: SourceSequence(sequence),
                attachments: ids
                    .iter()
                    .map(|&attachment_id| AttachmentReference {
                        attachment_id,
                        pending: false,
                    })
                    .collect(),
            },
            source_device_id: producer,
            provider_message_id: None,
            sender_address: Some("+15555550100".into()),
            recipients: vec![],
            body: String::new(),
            subject: None,
            transport: Transport::Mms,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        }
    };
    let descriptor = |attachment_id, remote: &str, sha: &str| MediaDescriptor {
        attachment_id,
        remote_object_id: remote.into(),
        media_type: "image/png".into(),
        display_name: "a.png".into(),
        plaintext_bytes: 10,
        ciphertext_bytes: 100,
        ciphertext_sha256: sha.into(),
        stream_version: media::STREAM_VERSION,
        file_key: [1; 32],
    };
    let mut producer_sequence = 0;
    let mut seal = |payload: PrivatePayload| {
        producer_sequence += 1;
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: producer,
            producer_sequence: SourceSequence(producer_sequence),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        let plain = serde_json::to_vec(&payload).unwrap();
        let sealed = encrypt(&event_key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
        envelope.ciphertext = seal_frame(&sealed);
        envelope
    };
    let (sha, other_sha) = ("a".repeat(64), "b".repeat(64));
    let (r1, r2) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let [a, b, c, d, e] = [(); 5].map(|_| AttachmentId::new());
    let records = [
        seal(PrivatePayload::MmsMessage {
            message: message(&[a]),
            media: vec![descriptor(a, &r1, &sha)],
            media_meta: vec![],
        }),
        // Rebinding an existing attachment ID to different metadata.
        seal(PrivatePayload::MmsMessage {
            message: message(&[a]),
            media: vec![descriptor(a, &r2, &other_sha)],
            media_meta: vec![],
        }),
        // Descriptor count mismatch.
        seal(PrivatePayload::MmsMessage {
            message: message(&[b, c]),
            media: vec![descriptor(b, &r1, &sha)],
            media_meta: vec![],
        }),
        // Descriptor order mismatch.
        seal(PrivatePayload::MmsMessage {
            message: message(&[b, c]),
            media: vec![descriptor(c, &r1, &sha), descriptor(b, &r2, &sha)],
            media_meta: vec![],
        }),
        // Invalid descriptor (digest not 64 lowercase hex).
        seal(PrivatePayload::MmsMessage {
            message: message(&[d]),
            media: vec![descriptor(d, &r1, "zz")],
            media_meta: vec![],
        }),
        // MMS payload missing media.
        seal(PrivatePayload::MmsMessage {
            message: message(&[e]),
            media: vec![],
            media_meta: vec![],
        }),
        // MMS transport smuggled through the SMS variant.
        seal(PrivatePayload::Message(message(&[e]))),
    ];
    for (index, envelope) in records.iter().enumerate() {
        assert_eq!(
            client.ingest(envelope, Cursor(index as u64 + 1)).unwrap(),
            IngestResult::Journaled
        );
    }
    let report = client.apply_pending(100).unwrap();
    assert_eq!((report.applied, report.quarantined), (1, 6));
    let reasons: Vec<_> = client
        .quarantined()
        .unwrap()
        .into_iter()
        .map(|q| q.reason)
        .collect();
    use QuarantineReason::{InvalidPayload as Invalid, PayloadConflict as Conflict};
    assert_eq!(
        reasons,
        vec![Conflict, Invalid, Invalid, Invalid, Invalid, Invalid]
    );
    assert_eq!(client.messages(conversation).unwrap().len(), 1);
    assert_eq!(
        client.attachment_info(a).unwrap().state,
        AttachmentState::PendingDownload
    );
    assert_eq!(
        client.pending_downloads().unwrap()[0]
            .remote_object_id
            .as_deref(),
        Some(r1.as_str()),
        "first binding kept"
    );
    for id in [b, c, d, e] {
        assert_eq!(
            client.attachment_info(id),
            Err(Error::NotFound),
            "rolled back"
        );
    }
}

#[test]
fn batch_reads_stop_at_the_byte_budget_before_allocating() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE t(cursor INTEGER PRIMARY KEY, wire BLOB NOT NULL)")
        .unwrap();
    let near_limit = MAX_RAW_ENVELOPE_BYTES; // largest stored wire (oversize input -> marker)
    for cursor in 1..=6 {
        conn.execute(
            "INSERT INTO t VALUES(?, zeroblob(?))",
            params![cursor, near_limit as i64],
        )
        .unwrap();
    }
    for cursor in 7..=1_500 {
        conn.execute("INSERT INTO t VALUES(?, x'00')", params![cursor])
            .unwrap();
    }
    let batch = |after: i64, limit: i64| -> Vec<i64> {
        let mut query = conn
            .prepare(
                "SELECT LENGTH(wire),cursor,wire FROM t WHERE cursor>? ORDER BY cursor LIMIT ?",
            )
            .unwrap();
        let rows: Vec<(i64, Vec<u8>)> = take_within_budget(
            query.query(params![after, limit]).unwrap(),
            MAX_SNAPSHOT_PAGE_BYTES,
            |r| Ok((r.get(1)?, r.get(2)?)),
        )
        .unwrap();
        let bytes: usize = rows.iter().map(|(_, w)| w.len()).sum();
        assert!(rows.len() == 1 || bytes <= MAX_SNAPSHOT_PAGE_BYTES);
        rows.into_iter().map(|(cursor, _)| cursor).collect()
    };
    // limit 1000 with near-limit records: the 8 MiB budget, not the count, ends the batch,
    // and the result is the ordered prefix.
    assert_eq!(batch(0, 1_000), vec![1, 2, 3, 4]);
    assert_eq!(
        batch(4, 1_000),
        vec![5, 6].into_iter().chain(7..=1_004).collect::<Vec<_>>()
    );
    // Small records: the count limit still applies.
    assert_eq!(batch(6, 1_000).len(), 1_000);
    // A single record larger than the budget is still taken alone (always progress).
    conn.execute(
        "INSERT INTO t VALUES(2000, zeroblob(?))",
        params![MAX_SNAPSHOT_PAGE_BYTES as i64 + 1],
    )
    .unwrap();
    conn.execute("INSERT INTO t VALUES(2001, x'00')", [])
        .unwrap();
    assert_eq!(batch(1_999, 1_000), vec![2000]);
}

#[test]
fn sqlcipher_file_reopens_with_the_compatible_connection_settings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("client.db");
    let key = DatabaseKey::new(&[7; 32]).unwrap();
    let conn = Connection::open(&path).unwrap();
    apply_database_key(&conn, &key).unwrap();
    conn.execute_batch("CREATE TABLE proof(value INTEGER); INSERT INTO proof VALUES(7);")
        .unwrap();
    drop(conn);

    let wrong_key = DatabaseKey::new(&[8; 32]).unwrap();
    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        apply_database_key(&conn, &wrong_key),
        Err(Error::WrongDatabaseKey)
    );
    drop(conn);

    let conn = Connection::open(&path).unwrap();
    apply_database_key(&conn, &key).unwrap();
    let value: i64 = conn
        .query_row("SELECT value FROM proof", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, 7);
    let temp_store: i64 = conn
        .query_row("PRAGMA temp_store", [], |row| row.get(0))
        .unwrap();
    assert_eq!(temp_store, 2);
}

#[test]
fn frame_rejects_short_ciphertext() {
    assert!(open_frame(&[0; AEAD_FRAME_MIN_BYTES - 1]).is_none());
    assert!(open_frame(&[0; AEAD_FRAME_MIN_BYTES]).is_some());
}

#[test]
fn invalid_mms_own_address_events_quarantine_without_wedging_following_records() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
    let producer = DeviceId::new();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("own-address.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[5; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let seal = |payload: PrivatePayload, sequence: u64| {
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: producer,
            producer_sequence: SourceSequence(sequence),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        let plain = serde_json::to_vec(&payload).unwrap();
        envelope.ciphertext =
            seal_frame(&encrypt(&event_key, &envelope.aad_bytes().unwrap(), &plain).unwrap());
        envelope
    };
    let payload = |address: &str, revision| PrivatePayload::MmsOwnAddress {
        source_device_id: producer,
        subscription_id: "sim-1".into(),
        address: address.into(),
        revision,
    };
    for (cursor, envelope) in [
        seal(payload("invalid address", 1), 1),
        seal(payload("+15555550100", u64::MAX), 2),
        seal(payload("+15555550100", 2), 3),
    ]
    .iter()
    .enumerate()
    {
        client.ingest(envelope, Cursor(cursor as u64 + 1)).unwrap();
    }
    let report = client.apply_pending(10).unwrap();
    assert_eq!((report.applied, report.quarantined), (1, 2));
    let store = client.lock().unwrap();
    let revision: i64 = store.conn.query_row(
            "SELECT revision FROM mms_own_addresses WHERE source_device_id=? AND subscription_id='sim-1'",
            params![producer.to_string()],
            |row| row.get(0),
        ).unwrap();
    assert_eq!(revision, 2);
}

#[test]
fn inbound_mms_bounds_apply_even_when_body_is_present() {
    let producer = DeviceId::new();
    let mut message = MessagePayload {
        reply_to: None,
        record: MessageRecord {
            message_id: MessageId::new(),
            conversation_id: ConversationId::new(),
            source_sequence: SourceSequence(1),
            attachments: Vec::new(),
        },
        source_device_id: producer,
        provider_message_id: None,
        sender_address: Some("+15555550101".into()),
        recipients: vec!["+15555550100".into()],
        subject: None,
        body: "body".into(),
        transport: Transport::Mms,
        direction: Direction::Incoming,
        rcs_capture: false,
        imported: false,
        sent_at_ms: None,
        ordered_at_ms: None,
        mms_context: Some(MmsContext {
            source_generation: "generation".into(),
            subscription_id: "sim-1".into(),
            provider_thread_id: Some("thread".into()),
        }),
    };
    message.record.attachments = (0..=MAX_MMS_ATTACHMENTS)
        .map(|_| AttachmentReference {
            attachment_id: AttachmentId::new(),
            pending: false,
        })
        .collect();
    assert!(!valid_message(&message, producer));
    message.record.attachments.clear();
    message.recipients = vec!["x".repeat(MAX_ADDRESS_BYTES + 1)];
    assert!(!valid_message(&message, producer));
    message.recipients = (0..=MAX_MMS_RECIPIENTS)
        .map(|_| "+15555550100".into())
        .collect();
    assert!(!valid_message(&message, producer));
    message.recipients.clear();
    message.subject = Some("x".repeat(MAX_BODY_BYTES + 1));
    assert!(!valid_message(&message, producer));
    message.subject = None;
    message.mms_context.as_mut().unwrap().subscription_id = "x".repeat(MAX_SUBSCRIPTION_BYTES + 1);
    assert!(!valid_message(&message, producer));
}

#[test]
fn native_cache_decoder_recovery_reports_pages_and_matches_noop() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};

    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let device_id = DeviceId::new();
    let source = Client::open(
        ClientConfig {
            database_path: dir.path().join("source.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[5; 32]).unwrap(),
    )
    .unwrap();
    source
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let acquisition = source
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "generation".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "provider-1".into(),
                provider_thread_id: Some("thread-1".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+15555550101".into()),
            recipients: vec!["+15555550100".into()],
            subject: Some("subject".into()),
            body: "old message".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    source
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    source.set_mms_own_address("sim-1", "+15555550100").unwrap();
    let envelopes = source.pending_outbox_without_capability().unwrap();
    assert_eq!(envelopes.len(), 2);
    let clients: Vec<_> = ["progress.db", "baseline.db"]
            .iter()
            .map(|name| {
                let config = ClientConfig {
                    database_path: dir.path().join(name),
                    vault_id,
                    device_id,
                };
                let client = Client::open(config, DatabaseKey::new(&[6; 32]).unwrap()).unwrap();
                client.unlock(&profile, &header, "correct horse battery staple").unwrap();
                for (index, envelope) in envelopes.iter().enumerate() {
                    client.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
                }
                assert_eq!(client.apply_pending(10).unwrap().applied, 2);
                let store = client.lock().unwrap();
                store.conn.execute("DELETE FROM mms_own_addresses", []).unwrap();
                store.conn.execute("UPDATE journal SET status='quarantined',reason='invalid_payload',historical=0 WHERE cursor=1", []).unwrap();
                for cursor in 3..=300 {
                    store.conn.execute(
                        "INSERT INTO journal(cursor,key_epoch,wire,status,reason) VALUES(?,1,X'01',?,?)",
                        params![cursor, if cursor % 2 == 0 { "applied" } else { "quarantined" }, if cursor % 2 == 0 { None } else { Some("invalid_payload") }],
                    ).unwrap();
                }
                store.conn.execute(
                    "INSERT INTO journal(cursor,key_epoch,wire,status,reason) VALUES(301,1,X'01','pending',NULL),(302,2,X'01','applied',NULL),(303,1,X'01','quarantined','authentication_failed')",
                    [],
                ).unwrap();
                store.conn.execute("DELETE FROM metadata WHERE k='decoder_revision:1'", []).unwrap();
                drop(store);
                client
            })
            .collect();
    let cache = clients[0].export_native_key_cache(1).unwrap();
    let snapshot = |client: &Client| {
        let store = client.lock().unwrap();
        let mut query = store
            .conn
            .prepare("SELECT cursor,status,reason,historical FROM journal ORDER BY cursor")
            .unwrap();
        let journal = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut query = store.conn.prepare("SELECT source_device_id,subscription_id,address,revision FROM mms_own_addresses ORDER BY source_device_id,subscription_id").unwrap();
        let addresses = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        (
            journal,
            addresses,
            get_meta(&store.conn, "decoder_revision:1").unwrap(),
        )
    };
    let before = snapshot(&clients[0]);
    assert_eq!(before, snapshot(&clients[1]));
    let mut progress = Vec::new();
    clients[0]
        .import_native_key_cache_with_progress(&cache, &mut |event| progress.push(event))
        .unwrap();
    clients[1].import_native_key_cache(&cache).unwrap();
    assert_eq!(
        progress.iter().map(|p| p.completed).collect::<Vec<_>>(),
        vec![256, 300, 300]
    );
    assert!(progress.iter().all(|p| p.epoch == 1 && p.total == 300));
    let after = snapshot(&clients[0]);
    assert_ne!(before.0, after.0);
    assert!(before.1.is_empty());
    assert_eq!(after.1.len(), 1);
    assert_eq!(after.0[0].1, "pending");
    assert_eq!(after.0[0].2, None);
    assert_eq!(after.0[0].3, 1);
    assert_eq!(after.2.as_deref(), Some(DECODER_REVISION));
    assert_eq!(after, snapshot(&clients[1]));
    progress.clear();
    clients[0]
        .import_native_key_cache_with_progress(&cache, &mut |event| progress.push(event))
        .unwrap();
    assert!(progress.is_empty());
}

#[test]
fn decoder_recovery_without_epoch_keys_does_not_report_progress() {
    let dir = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("locked.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[6; 32]).unwrap(),
    )
    .unwrap();
    let mut store = client.lock().unwrap();
    let (conn, ctx) = store.parts();
    assert!(ctx.keys.get(&1).is_none());
    assert_ne!(
        get_meta(conn, "decoder_revision:1").unwrap().as_deref(),
        Some(DECODER_REVISION)
    );
    let mut progress = Vec::new();
    recover_decoder_revision(conn, &ctx, 1, &mut |event| progress.push(event)).unwrap();
    assert!(progress.is_empty());
    assert_ne!(
        get_meta(conn, "decoder_revision:1").unwrap().as_deref(),
        Some(DECODER_REVISION)
    );
}

#[test]
fn revision_17_recovers_only_valid_authenticated_v2_capabilities() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("recovery.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[6; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
    for (cursor, version) in [(1, 2), (2, 1), (3, 3), (4, 2)] {
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: DeviceId::new(),
            producer_sequence: SourceSequence(1),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        let plain = serde_json::to_vec(&PrivatePayload::NetworkRecordsCapability(
            networks::payload::NetworkRecordsCapability { version },
        ))
        .unwrap();
        envelope.ciphertext =
            seal_frame(&encrypt(&key, &envelope.aad_bytes().unwrap(), &plain).unwrap());
        if cursor == 4 {
            let last = envelope.ciphertext.len() - 1;
            envelope.ciphertext[last] ^= 1;
        }
        client.ingest(&envelope, Cursor(cursor)).unwrap();
    }
    let mut store = client.lock().unwrap();
    store
        .conn
        .execute(
            "UPDATE journal SET status='quarantined',reason='invalid_payload',historical=0",
            [],
        )
        .unwrap();
    set_meta(&store.conn, "decoder_revision:1", "16").unwrap();
    let (conn, ctx) = store.parts();
    assert_eq!(decoder_revision_needs_applied(17), Some(false));
    recover_epoch_page(conn, &ctx, 1, 10).unwrap();
    let states: Vec<(String, i64)> = conn
        .prepare("SELECT status,historical FROM journal ORDER BY cursor")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        states,
        vec![
            ("pending".into(), 1),
            ("quarantined".into(), 0),
            ("quarantined".into(), 0),
            ("quarantined".into(), 0)
        ]
    );
}

#[test]
fn native_cache_decoder_recovery_replays_only_authenticated_events_as_history() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let source_cfg = ClientConfig {
        database_path: dir.path().join("source.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let target_cfg = ClientConfig {
        database_path: dir.path().join("target.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let source_device_id = source_cfg.device_id;
    let source = Client::open(source_cfg, DatabaseKey::new(&[5; 32]).unwrap()).unwrap();
    source
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let target = Client::open(target_cfg.clone(), DatabaseKey::new(&[6; 32]).unwrap()).unwrap();
    target
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let acquisition = source
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "generation".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "provider-1".into(),
                provider_thread_id: Some("thread-1".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+15555550101".into()),
            recipients: vec!["+15555550100".into()],
            subject: Some("subject".into()),
            body: "old message".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    let captured = source
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    source.set_mms_own_address("sim-1", "+15555550100").unwrap();
    let envelopes = source.pending_outbox_without_capability().unwrap();
    assert_eq!(envelopes.len(), 2);
    for (index, envelope) in envelopes.iter().enumerate() {
        target.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
    }
    assert_eq!(target.apply_pending(10).unwrap().applied, 2);
    let cache = target.export_native_key_cache(1).unwrap();
    {
        let store = target.lock().unwrap();
        store
            .conn
            .execute(
                "DELETE FROM messages WHERE id=?",
                params![captured.message_id.to_string()],
            )
            .unwrap();
        store
            .conn
            .execute("DELETE FROM banner_candidates", [])
            .unwrap();
        store
            .conn
            .execute("DELETE FROM mms_own_addresses", [])
            .unwrap();
        store.conn.execute("UPDATE journal SET status='quarantined',reason='invalid_payload',historical=0 WHERE cursor=1", []).unwrap();
        store
            .conn
            .execute(
                "DELETE FROM metadata WHERE k IN ('decoder_revision','decoder_revision:1')",
                [],
            )
            .unwrap();
    }
    drop(target);
    let recovered = Client::open(target_cfg, DatabaseKey::new(&[6; 32]).unwrap()).unwrap();
    let mut progress = Vec::new();
    recovered
        .import_native_key_cache_with_progress(&cache, &mut |event| progress.push(event))
        .unwrap();
    assert_eq!(progress.last().unwrap().completed, 2);
    assert_eq!(progress.last().unwrap().total, 2);
    {
        let store = recovered.lock().unwrap();
        let (status, historical): (String, i64) = store
            .conn
            .query_row(
                "SELECT status,historical FROM journal WHERE cursor=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), historical), ("pending", 1));
        let own: String = store.conn.query_row(
                "SELECT address FROM mms_own_addresses WHERE source_device_id=? AND subscription_id='sim-1'",
                params![source_device_id.to_string()],
                |row| row.get(0),
            ).unwrap();
        assert_eq!(own, "+15555550100");
    }
    assert_eq!(recovered.apply_pending(10).unwrap().applied, 1);
    assert_eq!(
        recovered.messages(captured.conversation_id).unwrap().len(),
        1
    );
    assert!(recovered.pending_banner_candidates(10).unwrap().is_empty());
}

#[test]
fn passphrase_decoder_recovery_hydrates_applied_mms_context_in_place() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let source = Client::open(
        ClientConfig {
            database_path: dir.path().join("hydrate-source.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[3; 32]).unwrap(),
    )
    .unwrap();
    source
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let target_cfg = ClientConfig {
        database_path: dir.path().join("hydrate-target.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let target = Client::open(target_cfg.clone(), DatabaseKey::new(&[4; 32]).unwrap()).unwrap();
    target
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let acquisition = source
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "generation".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "hydrate".into(),
                provider_thread_id: Some("thread-1".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+15555550101".into()),
            recipients: vec!["+15555550100".into()],
            subject: Some("restored subject".into()),
            body: "hydrate".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    let captured = source
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    let envelope = source
        .pending_outbox_without_capability()
        .unwrap()
        .remove(0);
    target.ingest(&envelope, Cursor(1)).unwrap();
    target.apply_pending(10).unwrap();
    {
        let store = target.lock().unwrap();
        let encoded: String = store
            .conn
            .query_row(
                "SELECT payload FROM messages WHERE id=?",
                params![captured.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let mut old: MessagePayload = decode(encoded.as_bytes()).unwrap();
        old.mms_context = None;
        old.subject = None;
        store
            .conn
            .execute(
                "UPDATE messages SET payload=? WHERE id=?",
                params![json(&old).unwrap(), captured.message_id.to_string()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "DELETE FROM metadata WHERE k IN ('decoder_revision','decoder_revision:1')",
                [],
            )
            .unwrap();
    }
    drop(target);
    let recovered = Client::open(target_cfg, DatabaseKey::new(&[4; 32]).unwrap()).unwrap();
    recovered
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let messages = recovered.messages(captured.conversation_id).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload.record.message_id, captured.message_id);
    assert_eq!(
        messages[0].payload.subject.as_deref(),
        Some("restored subject")
    );
    assert!(messages[0].payload.mms_context.is_some());
}

#[test]
fn decoder_recovery_waits_for_each_epoch_and_never_reopens_commands_or_dismissals() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let p1 = KeyProfile::new(vault_id.0, 1).unwrap();
    let p2 = KeyProfile::new(vault_id.0, 2).unwrap();
    let root1 = derive_root_key("correct horse battery staple", &p1).unwrap();
    let root2 = derive_root_key("correct horse battery staple", &p2).unwrap();
    let h1 = create_vault_check_header(&root1, p1.clone()).unwrap();
    let h2 = create_vault_check_header(&root2, p2.clone()).unwrap();
    let source_cfg = ClientConfig {
        database_path: dir.path().join("epoch-source.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let target_cfg = ClientConfig {
        database_path: dir.path().join("epoch-target.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let source_device = source_cfg.device_id;
    let source = Client::open(source_cfg, DatabaseKey::new(&[1; 32]).unwrap()).unwrap();
    let target = Client::open(target_cfg.clone(), DatabaseKey::new(&[2; 32]).unwrap()).unwrap();
    for client in [&source, &target] {
        client
            .unlock(&p1, &h1, "correct horse battery staple")
            .unwrap();
        client
            .unlock(&p2, &h2, "correct horse battery staple")
            .unwrap();
    }
    source.activate_epoch(2).unwrap();
    let acquisition = source
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "generation".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "epoch-two".into(),
                provider_thread_id: Some("thread".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+15555550101".into()),
            recipients: vec!["+15555550100".into()],
            subject: None,
            body: "recover epoch two".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    source
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    source
        .queue_mms(
            OutgoingMms {
                conversation_id: ConversationId::new(),
                recipients: vec!["+15555550101".into()],
                body: "command stays quarantined".into(),
                attachment_ids: vec![],
                subject: None,
            },
            GatewayRoute::Carrier {
                gateway_device_id: target_cfg.device_id,
                subscription_id: "sim-1".into(),
            },
        )
        .unwrap();
    let mut envelopes = source.pending_outbox_without_capability().unwrap();
    assert_eq!(envelopes.len(), 2);
    let message_cursor = envelopes
        .iter()
        .position(|envelope| envelope.purpose == EnvelopePurpose::Event)
        .unwrap() as i64
        + 1;
    let event_key = derive_purpose_key(&root2, &p2, KeyPurpose::Event).unwrap();
    let mut dismissal = Envelope {
        owner_only: false,
        protocol_version: PROTOCOL_VERSION,
        envelope_id: EnvelopeId::new(),
        command_id: None,
        vault_id,
        producer_device_id: source_device,
        producer_sequence: SourceSequence(3),
        key_epoch: 2,
        crypto_suite: p2.crypto_suite,
        profile_fingerprint: p2.fingerprint().unwrap(),
        purpose: EnvelopePurpose::Event,
        route: None,
        compaction: None,
        origin_tag: None,
        ciphertext: Vec::new(),
    };
    let plain = serde_json::to_vec(&PrivatePayload::NotificationDismiss {
        target: NotificationTarget {
            source_device_id: target_cfg.device_id.to_string(),
            notification_key: "notification".into(),
            lifetime: "lifetime".into(),
        },
    })
    .unwrap();
    dismissal.ciphertext =
        seal_frame(&encrypt(&event_key, &dismissal.aad_bytes().unwrap(), &plain).unwrap());
    envelopes.push(dismissal);
    for (index, envelope) in envelopes.iter().enumerate() {
        target.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
    }
    {
        let store = target.lock().unwrap();
        store
            .conn
            .execute(
                "UPDATE journal SET status='quarantined',reason='invalid_payload',historical=0",
                [],
            )
            .unwrap();
        store
            .conn
            .execute(
                "DELETE FROM metadata WHERE k IN ('decoder_revision:1','decoder_revision:2')",
                [],
            )
            .unwrap();
    }
    drop(target);
    let recovered = Client::open(target_cfg, DatabaseKey::new(&[2; 32]).unwrap()).unwrap();
    recovered
        .unlock(&p1, &h1, "correct horse battery staple")
        .unwrap();
    {
        let store = recovered.lock().unwrap();
        let pending: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM journal WHERE status='pending'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            pending, 0,
            "epoch two cannot recover with only epoch one installed"
        );
    }
    recovered
        .unlock(&p2, &h2, "correct horse battery staple")
        .unwrap();
    {
        let store = recovered.lock().unwrap();
        let rows: Vec<(i64, String, i64)> = store
            .conn
            .prepare("SELECT cursor,status,historical FROM journal ORDER BY cursor")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            (1..=3)
                .map(|cursor| {
                    if cursor == message_cursor {
                        (cursor, "pending".into(), 1)
                    } else {
                        (cursor, "quarantined".into(), 0)
                    }
                })
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(recovered.apply_pending(10).unwrap().applied, 1);
    assert!(recovered.pending_commands().unwrap().is_empty());
    let store = recovered.lock().unwrap();
    let dismissals: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM notification_dismissals", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(dismissals, 0);
}

#[test]
fn compact_notification_header_stripping_is_quarantined_after_real_receive() {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let sender = Client::open(
        ClientConfig {
            database_path: dir.path().join("sender.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[11; 32]).unwrap(),
    )
    .unwrap();
    sender
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    sender.set_server_compaction_state(true, true).unwrap();
    sender
        .capture_notification(NotificationCapture {
            notification_key: "n".into(),
            instance: "i".into(),
            package_name: "p".into(),
            app_name: "app".into(),
            app_icon_png_base64: None,
            title: "title".into(),
            text: "text".into(),
            category: None,
            posted_at: 1,
            dismissible: true,
            mark_read_supported: false,
        })
        .unwrap();
    let mut envelope: Envelope = sender
        .pending_outbox_without_capability()
        .unwrap()
        .remove(0);
    assert!(envelope.compaction.is_some());
    envelope.compaction = None;
    let receiver = Client::open(
        ClientConfig {
            database_path: dir.path().join("receiver.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[12; 32]).unwrap(),
    )
    .unwrap();
    receiver
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    assert_eq!(
        receiver.ingest(&envelope, Cursor(1)).unwrap(),
        IngestResult::Journaled
    );
    let report = receiver.apply_pending(10).unwrap();
    assert_eq!(report.quarantined, 1);
}

fn compaction_test_client(
    dir: &tempfile::TempDir,
    name: &str,
    vault_id: VaultId,
) -> (Client, KeyProfile, VaultCheckHeader) {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join(name),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[21; 32]).unwrap(),
    )
    .unwrap();
    (client, profile, header)
}

#[test]
fn owed_deletion_members_wait_for_the_active_compaction_key() {
    let dir = tempfile::TempDir::new().unwrap();
    let (client, profile, header) = compaction_test_client(&dir, "owed-v1.db", VaultId::new());
    let passphrase = "correct horse battery staple";
    client.unlock(&profile, &header, passphrase).unwrap();
    let v2 = client
        .export_native_key_cache(1)
        .unwrap()
        .native_storage_bytes()
        .to_vec();
    let mut v1 = v2[..LEGACY_KEY_CACHE_BYTES].to_vec();
    v1[4] = 1;
    client
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE key_cache_checks SET check_value=? WHERE epoch=1",
            params![key_cache_check(&v1).as_slice()],
        )
        .unwrap();
    let config = client.lock().unwrap().config.clone();
    drop(client);
    let reopened = Client::open(config, DatabaseKey::new(&[21; 32]).unwrap()).unwrap();
    reopened
        .import_native_key_cache(&NativeKeyCache::from_native_storage(v1))
        .unwrap();
    reopened.set_server_compaction_state(true, true).unwrap();
    // What a receiver holds after applying a fence and before its members are sent.
    let owner = DeviceId::new().to_string();
    let owed_rows = |client: &Client| -> i64 {
        client
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT COUNT(*) FROM contact_book_deletion_completion_contacts",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    {
        let store = reopened.lock().unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO contact_book_deletion_completion(book_id,owner_device_id,generation,gate_cursor) VALUES('b',?,1,0)",
                    params![owner],
                )
                .unwrap();
        store
                .conn
                .execute(
                    "INSERT INTO contact_book_deletion_completion_contacts(book_id,owner_device_id,contact_id) VALUES('b',?,'c1')",
                    params![owner],
                )
                .unwrap();
        // The owed contact's open publication, which the drain needs to owe a member.
        store
                .conn
                .execute(
                    "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity,terminal) VALUES(?,2,'contact:b:c1',0)",
                    params![owner],
                )
                .unwrap();
        store
            .conn
            .execute(
                "INSERT OR REPLACE INTO metadata(k,v) VALUES('contact_completion_replay_head','0')",
                [],
            )
            .unwrap();
    }

    // The event key is installed but the compaction key is not: nothing is drainable, so the
    // host is told there is no pending apply, and a pass neither spins nor drops the work.
    assert!(!reopened.sync_work_status().unwrap().pending_apply);
    reopened.apply_pending(100).unwrap();
    assert_eq!(owed_rows(&reopened), 1);
    assert!(!reopened.sync_work_status().unwrap().pending_apply);

    // The passphrase unlock installs the compaction key, and the owed member is published.
    reopened.unlock(&profile, &header, passphrase).unwrap();
    assert!(reopened.sync_work_status().unwrap().pending_apply);
    reopened.apply_pending(100).unwrap();
    assert_eq!(owed_rows(&reopened), 0);
    assert_eq!(
        reopened.pending_outbox_without_capability().unwrap().len(),
        1,
        "the owed member is queued after unlock"
    );
}

/// Sealed outbox rows as (sequence, compaction header), excluding capability records.
fn sealed_compaction(client: &Client) -> Vec<(u64, Option<CompactionMetadata>)> {
    let mut guard = client.lock().unwrap();
    let (conn, ctx) = guard.parts();
    let rows: Vec<(i64, Vec<u8>)> = {
        let mut q = conn
            .prepare("SELECT seq,wire FROM outbox WHERE wire IS NOT NULL ORDER BY seq")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    rows.into_iter()
        .map(|(seq, wire)| {
            (
                seq as u64,
                serde_json::from_slice::<Envelope>(&wire).unwrap(),
            )
        })
        .filter(|(_, envelope)| !crate::test_support::is_capability_envelope(&ctx, envelope))
        .map(|(seq, envelope)| (seq, envelope.compaction))
        .collect()
}

#[test]
fn compactable_rows_are_withheld_unchanged_while_server_support_is_absent() {
    let dir = tempfile::TempDir::new().unwrap();
    let (client, profile, header) = compaction_test_client(&dir, "withheld.db", VaultId::new());
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    client.set_server_compaction_state(true, true).unwrap();
    client.capture_notification(notification("marked")).unwrap();
    let target = client.notification_snapshot().unwrap().notifications[0]
        .target
        .clone();
    client.dismiss_notification(target).unwrap();
    client.set_server_compaction_supported(false).unwrap();
    client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+12025550100".into(),
            body: "legacy".into(),
            provider_message_id: Some("legacy-1".into()),
            imported: false,
        })
        .unwrap();
    let marked = sealed_compaction(&client);
    assert_eq!(marked.len(), 3);
    assert!(
        marked[0].1.is_some() && marked[1].1.as_ref().unwrap().terminal,
        "dismissal is a terminal root"
    );
    assert!(
        marked[2].1.is_none(),
        "rows queued without support carry no header"
    );
    let before: Vec<Vec<u8>> = {
        let store = client.lock().unwrap();
        let mut q = store
            .conn
            .prepare("SELECT wire FROM outbox ORDER BY seq")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    // Unsupported: only the header-free SMS row may upload.
    let pending = client.pending_outbox_without_capability().unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].compaction.is_none());
    // Support returns: the withheld rows upload byte-identical (never resealed).
    client.set_server_compaction_supported(true).unwrap();
    let pending = client.pending_outbox_without_capability().unwrap();
    assert_eq!(pending.len(), 3);
    let after: Vec<Vec<u8>> = {
        let store = client.lock().unwrap();
        let mut q = store
            .conn
            .prepare("SELECT wire FROM outbox ORDER BY seq")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(before, after);
    // Every queued row, including the capability record, is uploaded byte-identical.
    let all = client.pending_outbox().unwrap();
    assert_eq!(
        all.iter()
            .map(|e| serde_json::to_vec(e).unwrap())
            .collect::<Vec<_>>(),
        after
    );
}

fn notification(text: &str) -> NotificationCapture {
    NotificationCapture {
        notification_key: "n".into(),
        instance: "i".into(),
        package_name: "p".into(),
        app_name: "app".into(),
        app_icon_png_base64: None,
        title: "title".into(),
        text: text.into(),
        category: None,
        posted_at: 1,
        dismissible: true,
        mark_read_supported: false,
    }
}

#[test]
fn deferred_seal_behind_a_large_backlog_keeps_capture_time_supersession_order() {
    let dir = tempfile::TempDir::new().unwrap();
    let (client, profile, header) = compaction_test_client(&dir, "backlog.db", VaultId::new());
    client.set_server_compaction_state(true, true).unwrap();
    // More than five seal batches of locked SMS (unlock, the capability record and each enqueue seal one batch), so later captures are not sealed by enqueue.
    for index in 0..(5 * MAX_SEAL_BATCH + 40) {
        client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+12025550100".into(),
                body: format!("locked {index}"),
                provider_message_id: Some(format!("p{index}")),
                imported: false,
            })
            .unwrap();
    }
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    assert_eq!(
        client.capture_notification(notification("one")).unwrap(),
        NotificationCaptureOutcome::Captured
    );
    assert_eq!(
        client.capture_notification(notification("two")).unwrap(),
        NotificationCaptureOutcome::Captured
    );
    client.remove_notification("n", "i").unwrap();
    let unsealed: i64 = client
        .lock()
        .unwrap()
        .conn
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE state='unsealed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        unsealed >= 3,
        "the notification rows must still be waiting behind the backlog"
    );
    while client.seal_pending_batch(MAX_SEAL_BATCH).unwrap() > 0 {}
    let own = client.lock().unwrap().config.device_id;
    let marked: Vec<_> = sealed_compaction(&client)
        .into_iter()
        .filter_map(|(seq, c)| c.map(|c| (seq, c)))
        .collect();
    assert_eq!(marked.len(), 3, "{marked:?}");
    let (post, update, removal) = (&marked[0], &marked[1], &marked[2]);
    assert!(post.1.supersedes.is_empty());
    assert_eq!(
        update.1.supersedes,
        vec![CompactionReference {
            producer_device_id: own,
            producer_sequence: SourceSequence(post.0)
        }]
    );
    assert_eq!(
        removal.1.supersedes,
        vec![CompactionReference {
            producer_device_id: own,
            producer_sequence: SourceSequence(update.0)
        }]
    );
    assert!(removal.1.terminal && !update.1.terminal);
    assert_eq!(
        client
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE state='unsealed'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn app_filter_supersedes_the_received_lww_winner_record() {
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let (writer, profile, header) = compaction_test_client(&dir, "writer.db", vault_id);
    let (other, _, _) = compaction_test_client(&dir, "other.db", vault_id);
    for client in [&writer, &other] {
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        client.set_server_compaction_state(true, true).unwrap();
    }
    let source = DeviceId::new().to_string();
    writer.set_app_muted(&source, "pkg", "App", true).unwrap();
    let (first_seq, first) = sealed_compaction(&writer).pop().unwrap();
    assert!(first.unwrap().supersedes.is_empty());
    let wire: Vec<u8> = writer
        .lock()
        .unwrap()
        .conn
        .query_row(
            "SELECT wire FROM outbox WHERE seq=?",
            params![first_seq as i64],
            |r| r.get(0),
        )
        .unwrap();
    let envelope: Envelope = serde_json::from_slice(&wire).unwrap();
    assert_eq!(
        other.ingest(&envelope, Cursor(1)).unwrap(),
        IngestResult::Journaled
    );
    assert_eq!(other.apply_pending(10).unwrap().quarantined, 0);
    other.set_app_muted(&source, "pkg", "App", false).unwrap();
    let (_, second) = sealed_compaction(&other).pop().unwrap();
    let writer_id = writer.lock().unwrap().config.device_id;
    assert_eq!(
        second.unwrap().supersedes,
        vec![CompactionReference {
            producer_device_id: writer_id,
            producer_sequence: SourceSequence(first_seq)
        }]
    );
}

#[test]
fn v1_cache_blocks_contact_capture_with_visible_needs_unlock_but_keeps_sms() {
    let dir = tempfile::TempDir::new().unwrap();
    let (client, profile, header) = compaction_test_client(&dir, "v1-contacts.db", VaultId::new());
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let v2 = client
        .export_native_key_cache(1)
        .unwrap()
        .native_storage_bytes()
        .to_vec();
    let mut v1 = v2[..LEGACY_KEY_CACHE_BYTES].to_vec();
    v1[4] = 1;
    client
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE key_cache_checks SET check_value=? WHERE epoch=1",
            params![key_cache_check(&v1).as_slice()],
        )
        .unwrap();
    let config = client.lock().unwrap().config.clone();
    drop(client);
    let reopened = Client::open(config.clone(), DatabaseKey::new(&[21; 32]).unwrap()).unwrap();
    reopened
        .import_native_key_cache(&NativeKeyCache::from_native_storage(v1))
        .unwrap();
    let ready: serde_json::Value =
        serde_json::from_str(&reopened.set_server_compaction_state(true, true).unwrap()).unwrap();
    assert_eq!(ready["state"], "needs_unlock");
    assert_eq!(ready["needs_unlock"], true);
    assert_eq!(ready["keys_unlocked"], true);
    assert_eq!(ready["contacts_ready"], false);
    let capture = serde_json::json!({"schema_version": 1,
            "book": {"id": "b", "owner_device_id": config.device_id.to_string(), "generation": "1", "state": "active"},
            "contacts": [{"id": "c", "book_id": "b", "display_name": "Ada"}]});
    let before: i64 = reopened
        .lock()
        .unwrap()
        .conn
        .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))
        .unwrap();
    assert!(matches!(
        reopened.capture_contact_book(&capture.to_string()),
        Err(Error::KeysUnavailable)
    ));
    let after: i64 = reopened
        .lock()
        .unwrap()
        .conn
        .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before, after, "no legacy contact history is queued");
    // SMS and notifications keep working (notifications stay legacy until unlock).
    reopened
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+12025550100".into(),
            body: "still works".into(),
            provider_message_id: Some("v1-sms".into()),
            imported: false,
        })
        .unwrap();
    reopened
        .capture_notification(notification("v1 legacy"))
        .unwrap();
    let pending = reopened.pending_outbox_without_capability().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|e| e.compaction.is_none()));
    // A passphrase unlock supplies the compaction key; contacts become ready.
    reopened
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let ready: serde_json::Value =
        serde_json::from_str(&reopened.contact_sync_readiness_json().unwrap()).unwrap();
    assert_eq!(ready["state"], "ready");
    reopened.capture_contact_book(&capture.to_string()).unwrap();
    // The legacy notification is referenced by the next record of its identity.
    reopened.remove_notification("n", "i").unwrap();
    let removal = reopened
        .pending_outbox()
        .unwrap()
        .into_iter()
        .rfind(|e| e.compaction.as_ref().is_some_and(|c| c.terminal))
        .unwrap();
    assert_eq!(removal.compaction.unwrap().supersedes.len(), 1);
}

fn epoch_profile(vault_id: VaultId, epoch: u32) -> (KeyProfile, VaultCheckHeader) {
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    let profile = KeyProfile::new(vault_id.0, epoch).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    (profile, header)
}

#[test]
fn missing_older_epoch_blocks_compaction_until_unlocked_then_backfill_references_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let (phone, p1, h1) = compaction_test_client(&dir, "epochs.db", vault_id);
    let (p2, h2) = epoch_profile(vault_id, 2);
    let pass = "correct horse battery staple";
    // Epoch 1, pre-upgrade: a legacy post sealed under epoch 1.
    phone.unlock(&p1, &h1, pass).unwrap();
    phone
        .capture_notification(notification("epoch one"))
        .unwrap();
    let old_post = phone.pending_outbox().unwrap().pop().unwrap();
    assert_eq!(old_post.key_epoch, 1);
    assert!(old_post.compaction.is_none());
    phone.ack_outbox(old_post.envelope_id).unwrap();
    phone.unlock(&p2, &h2, pass).unwrap();
    phone.activate_epoch(2).unwrap();
    let config = phone.lock().unwrap().config.clone();
    drop(phone);

    // Reopened with only the active epoch 2 (e.g. after a manual rotation on this device).
    let phone = Client::open(config.clone(), DatabaseKey::new(&[21; 32]).unwrap()).unwrap();
    phone.unlock(&p2, &h2, pass).unwrap();
    let ready: serde_json::Value =
        serde_json::from_str(&phone.set_server_compaction_state(true, true).unwrap()).unwrap();
    assert_eq!(ready["compaction_key_available"], true);
    assert_eq!(ready["backfill_complete"], true);
    // The legacy epoch-1 post and this device's epoch-1 capability record are both unreadable.
    assert_eq!(ready["backfill_unreadable"], 2);
    assert_eq!(ready["state"], "needs_unlock");
    assert_eq!(ready["contacts_ready"], false);
    let outbox_rows = |client: &Client| -> i64 {
        client
            .lock()
            .unwrap()
            .conn
            .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))
            .unwrap()
    };
    let before = outbox_rows(&phone);
    let capture = serde_json::json!({"schema_version": 1,
            "book": {"id": "b", "owner_device_id": config.device_id.to_string(), "generation": "1", "state": "active"},
            "contacts": [{"id": "c", "book_id": "b", "display_name": "Ada"}]});
    assert!(matches!(
        phone.capture_contact_book(&capture.to_string()),
        Err(Error::KeysUnavailable)
    ));
    assert_eq!(outbox_rows(&phone), before, "no contact row queued");
    // Notifications stay legacy (no marked terminal could strand the epoch-1 post).
    phone
        .capture_notification(notification("epoch two"))
        .unwrap();
    phone.remove_notification("n", "i").unwrap();
    assert!(
        phone
            .pending_outbox()
            .unwrap()
            .iter()
            .all(|e| e.compaction.is_none())
    );
    // Repeated steps never forget the skipped rows, and readiness stays blocked.
    let step: serde_json::Value =
        serde_json::from_str(&phone.compaction_backfill_step_json(100).unwrap()).unwrap();
    assert_eq!(step["backfill_unreadable"], 2);

    // Manual unlock of epoch 1: the next step learns the skipped post; queue empties.
    phone.unlock(&p1, &h1, pass).unwrap();
    let step: serde_json::Value =
        serde_json::from_str(&phone.compaction_backfill_step_json(100).unwrap()).unwrap();
    assert_eq!(step["backfill_unreadable"], 0);
    assert_eq!(step["state"], "ready");
    // A new lifetime's removal now references every earlier record of the key, including
    // the epoch-1 post that was skipped.
    phone
        .capture_notification(notification("after unlock"))
        .unwrap();
    phone.remove_notification("n", "i").unwrap();
    let mut pending = phone.pending_outbox().unwrap();
    let removal = pending.pop().unwrap();
    let post = pending.pop().unwrap();
    let post_meta = post.compaction.expect("marked once ready");
    // The first marked record of the key covers the skipped epoch-1 post and both
    // epoch-2 legacy records; the removal then supersedes that post.
    assert_eq!(post_meta.supersedes.len(), 3, "{:?}", post_meta.supersedes);
    assert!(post_meta.supersedes.contains(&CompactionReference {
        producer_device_id: config.device_id,
        producer_sequence: old_post.producer_sequence,
    }));
    let compaction = removal.compaction.expect("marked once ready");
    assert!(compaction.terminal);
    assert_eq!(
        compaction.supersedes,
        vec![CompactionReference {
            producer_device_id: config.device_id,
            producer_sequence: post.producer_sequence,
        }]
    );
    phone.capture_contact_book(&capture.to_string()).unwrap();
}

#[test]
fn readiness_drops_when_a_record_of_an_unknown_epoch_arrives_after_backfill() {
    let dir = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let (phone, p1, h1) = compaction_test_client(&dir, "late.db", vault_id);
    phone
        .unlock(&p1, &h1, "correct horse battery staple")
        .unwrap();
    let ready: serde_json::Value =
        serde_json::from_str(&phone.set_server_compaction_state(true, true).unwrap()).unwrap();
    assert_eq!(ready["state"], "ready");
    // A peer already on epoch 3 (this device has not unlocked it) sends an event.
    let (p3, h3) = epoch_profile(vault_id, 3);
    let (peer, _, _) = compaction_test_client(&dir, "peer.db", vault_id);
    peer.unlock(&p3, &h3, "correct horse battery staple")
        .unwrap();
    peer.set_server_compaction_state(true, true).unwrap();
    peer.set_app_muted(&DeviceId::new().to_string(), "pkg", "App", true)
        .unwrap();
    let envelope = peer.pending_outbox().unwrap().pop().unwrap();
    assert_eq!(
        phone.ingest(&envelope, Cursor(1)).unwrap(),
        IngestResult::Journaled
    );
    let ready: serde_json::Value =
        serde_json::from_str(&phone.contact_sync_readiness_json().unwrap()).unwrap();
    assert_eq!(ready["state"], "needs_unlock");
    assert_eq!(ready["backfill_unreadable"], 1);
    assert_eq!(ready["contacts_ready"], false);
    phone
        .unlock(&p3, &h3, "correct horse battery staple")
        .unwrap();
    phone.apply_pending(10).unwrap();
    let step: serde_json::Value =
        serde_json::from_str(&phone.compaction_backfill_step_json(10).unwrap()).unwrap();
    assert_eq!(step["backfill_unreadable"], 0);
    assert_eq!(step["state"], "ready");
}

#[test]
fn v1_restored_keys_reexport_the_same_v1_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let (client, profile, header) = compaction_test_client(&dir, "v1.db", VaultId::new());
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let v2 = client
        .export_native_key_cache(1)
        .unwrap()
        .native_storage_bytes()
        .to_vec();
    let mut v1 = v2[..LEGACY_KEY_CACHE_BYTES].to_vec();
    v1[4] = 1;
    // A database last unlocked before the upgrade recorded the V1 check.
    client
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE key_cache_checks SET check_value=? WHERE epoch=1",
            params![key_cache_check(&v1).as_slice()],
        )
        .unwrap();
    let config = client.lock().unwrap().config.clone();
    drop(client);
    let reopened = Client::open(config, DatabaseKey::new(&[21; 32]).unwrap()).unwrap();
    reopened
        .import_native_key_cache(&NativeKeyCache::from_native_storage(v1.clone()))
        .unwrap();
    assert_eq!(
        reopened
            .export_native_key_cache(1)
            .unwrap()
            .native_storage_bytes(),
        v1.as_slice()
    );
}

#[test]
fn malformed_v2_cache_with_legacy_length_is_rejected_without_panicking() {
    let dir = tempfile::TempDir::new().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("cache.db"),
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[3; 32]).unwrap(),
    )
    .unwrap();
    let mut malformed = vec![0; LEGACY_KEY_CACHE_BYTES];
    malformed[..4].copy_from_slice(KEY_CACHE_MAGIC);
    malformed[4] = KEY_CACHE_VERSION;
    assert!(matches!(
        client.import_native_key_cache(&NativeKeyCache::from_native_storage(malformed)),
        Err(Error::InvalidKeyCache)
    ));
}

const HANDOFF_PASSPHRASE: &str = "correct horse battery staple";

/// A handoff produced by real seal and open, with its root derived from `HANDOFF_PASSPHRASE`.
struct HandoffFixture {
    context: EnrollmentContext,
    handoff: VerifiedHandoff,
    profile: KeyProfile,
    header: VaultCheckHeader,
}

fn sealed_handoff_fixture(vault_id: Uuid, device_id: Uuid, key_epoch: u32) -> HandoffFixture {
    sealed_handoff_fixture_with_role(vault_id, device_id, key_epoch, EnrollmentRole::Gateway)
}

fn sealed_handoff_fixture_with_role(
    vault_id: Uuid,
    device_id: Uuid,
    key_epoch: u32,
    role: EnrollmentRole,
) -> HandoffFixture {
    use peppy_crypto::enrollment::{
        EnrollmentPurpose, HandoffRootPackage, TransferKeypair, open_handoff, seal_handoff,
    };
    use peppy_crypto::{create_vault_check_header, derive_root_key, profile_fingerprint_bytes};

    let profile = KeyProfile::new(vault_id, key_epoch).unwrap();
    let root = derive_root_key(HANDOFF_PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let sender = TransferKeypair::generate().unwrap();
    let recipient = TransferKeypair::generate().unwrap();
    let context = EnrollmentContext {
        purpose: EnrollmentPurpose::Phone,
        canonical_origin: "https://peppy.test".into(),
        vault_id,
        fingerprint: profile_fingerprint_bytes(&profile).unwrap(),
        key_epoch,
        enrollment_id: Uuid::new_v4(),
        server_nonce: [2; 32],
        owner_transfer_public_key: sender.public_key(),
        recipient_transfer_public_key: recipient.public_key(),
        recipient_signing_public_key: [3; 32],
        device_id,
        credential_digest: [4; 32],
        role,
    };
    let package = HandoffRootPackage::new(root, profile.clone(), header.clone()).unwrap();
    let encrypted = seal_handoff(&sender, &recipient.public_key(), &context, package).unwrap();
    let handoff = open_handoff(&recipient, &sender.public_key(), &context, &encrypted).unwrap();
    HandoffFixture {
        context,
        handoff,
        profile,
        header,
    }
}

fn handoff_test_client(
    directory: &tempfile::TempDir,
    name: &str,
    vault_id: VaultId,
    device_id: DeviceId,
) -> Client {
    Client::open(
        ClientConfig {
            database_path: directory.path().join(name),
            vault_id,
            device_id,
        },
        DatabaseKey::new(&[42; 32]).unwrap(),
    )
    .unwrap()
}

/// Everything a failed handoff import must leave untouched: the durable key rows and
/// metadata, the in-memory key status, and whether the epoch's cache is exportable.
#[derive(Debug, PartialEq, Eq)]
struct KeyState {
    profiles: Vec<(u32, String)>,
    checks: Vec<(u32, Vec<u8>)>,
    metadata: Vec<(String, String)>,
    status: KeyStatus,
    cache: Option<Vec<u8>>,
}

fn key_state(client: &Client, epoch: u32) -> KeyState {
    let rows = {
        let s = client.lock().unwrap();
        let profiles = s
            .conn
            .prepare("SELECT epoch,profile FROM key_epoch_profiles ORDER BY epoch")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let checks = s
            .conn
            .prepare("SELECT epoch,check_value FROM key_cache_checks ORDER BY epoch")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let metadata = s
            .conn
            .prepare("SELECT k,v FROM metadata ORDER BY k")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (profiles, checks, metadata)
    };
    KeyState {
        profiles: rows.0,
        checks: rows.1,
        metadata: rows.2,
        status: client.key_status().unwrap(),
        cache: client
            .export_native_key_cache(epoch)
            .ok()
            .map(|cache| cache.native_storage_bytes().to_vec()),
    }
}

#[test]
fn verified_handoff_requires_the_matching_header_profile_and_epoch() {
    use peppy_crypto::derive_root_key;
    use peppy_crypto::enrollment::verify_admission_signature;
    use peppy_crypto::enrollment::{derive_admission_keypair, open_handoff};

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "handoff.db", vault_id, device_id);
    let HandoffFixture {
        context,
        handoff,
        profile,
        ..
    } = sealed_handoff_fixture_with_role(vault_id.0, device_id.0, 4, EnrollmentRole::Owner);
    let verification_root = derive_root_key(HANDOFF_PASSPHRASE, &profile).unwrap();
    let admission_public_key = derive_admission_keypair(&verification_root)
        .unwrap()
        .public_key();
    let signature = handoff.sign_admission_context(&context).unwrap();
    assert!(verify_admission_signature(&admission_public_key, &context, &signature).unwrap());
    let mut tampered_context = context.clone();
    tampered_context.credential_digest[0] ^= 1;
    assert!(handoff.sign_admission_context(&tampered_context).is_err());
    client.import_verified_handoff(handoff).unwrap();
    assert_eq!(client.key_status().unwrap().unlocked_epochs, vec![4]);
    let sender = TransferKeypair::generate().unwrap();
    let recipient = TransferKeypair::generate().unwrap();
    let imported_context = EnrollmentContext {
        owner_transfer_public_key: sender.public_key(),
        recipient_transfer_public_key: recipient.public_key(),
        ..context
    };
    let encrypted = client
        .seal_phone_handoff(&sender, &imported_context)
        .unwrap();
    assert!(
        open_handoff(
            &recipient,
            &sender.public_key(),
            &imported_context,
            &encrypted
        )
        .is_ok()
    );
}

#[test]
fn borrowed_verified_handoff_import_can_retry_after_identity_failure() {
    let directory = tempfile::tempdir().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let fixture = sealed_handoff_fixture(vault_id.0, device_id.0, 4);
    let wrong = handoff_test_client(&directory, "wrong-retry.db", vault_id, DeviceId::new());
    assert!(
        wrong
            .import_verified_handoff_retryable(&fixture.handoff)
            .is_err()
    );

    let correct = handoff_test_client(&directory, "correct-retry.db", vault_id, device_id);
    correct
        .import_verified_handoff_retryable(&fixture.handoff)
        .unwrap();
    assert_eq!(correct.key_status().unwrap().active_epoch, Some(4));
}

#[test]
fn verified_handoff_local_identity_seal_binds_header_and_is_one_shot() {
    let directory = tempfile::tempdir().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let fixture = sealed_handoff_fixture(vault_id.0, device_id.0, 4);
    let client = handoff_test_client(&directory, "local-wrap.db", vault_id, device_id);
    client.import_verified_handoff(fixture.handoff).unwrap();

    let attacker_root = derive_root_key("attacker phrase", &fixture.profile).unwrap();
    let attacker_header =
        create_vault_check_header(&attacker_root, fixture.profile.clone()).unwrap();
    let aad = b"peppy-browser-local-identity-v1\0{}";
    let plaintext = [0_u8; 128];
    assert!(matches!(
        client.seal_local_identity(
            &fixture.profile,
            &fixture.header,
            b"other-purpose",
            &plaintext
        ),
        Err(Error::InvalidRequest("browser local identity"))
    ));
    assert!(matches!(
        client.seal_local_identity(&fixture.profile, &fixture.header, aad, &[0; 127]),
        Err(Error::InvalidRequest("browser local identity"))
    ));
    assert!(matches!(
        client.seal_local_identity(&fixture.profile, &attacker_header, aad, &plaintext),
        Err(Error::InvalidProfile)
    ));
    assert!(
        client
            .seal_local_identity(&fixture.profile, &fixture.header, aad, &plaintext)
            .is_ok()
    );
    assert!(matches!(
        client.seal_local_identity(&fixture.profile, &fixture.header, aad, &plaintext),
        Err(Error::KeysUnavailable)
    ));
}

#[test]
fn passphrase_cache_and_epoch_cutover_do_not_leave_local_identity_seal_capability() {
    let directory = tempfile::tempdir().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "no-local-wrap.db", vault_id, device_id);
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key(HANDOFF_PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    client
        .unlock(&profile, &header, HANDOFF_PASSPHRASE)
        .unwrap();
    let cache = client.export_native_key_cache(1).unwrap();
    client.import_native_key_cache(&cache).unwrap();
    assert!(matches!(
        client.seal_local_identity(
            &profile,
            &header,
            b"peppy-browser-local-identity-v1\0{}",
            &[0; 128]
        ),
        Err(Error::KeysUnavailable)
    ));

    let next = sealed_handoff_fixture(vault_id.0, device_id.0, 2);
    client.import_verified_handoff(next.handoff).unwrap();
    client.activate_epoch(2).unwrap();
    assert!(matches!(
        client.seal_local_identity(
            &next.profile,
            &next.header,
            b"peppy-browser-local-identity-v1\0{}",
            &[0; 128]
        ),
        Err(Error::KeysUnavailable)
    ));
}

#[test]
fn gateway_verified_handoff_does_not_retain_a_sealing_capability() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "gateway-handoff.db", vault_id, device_id);
    let fixture = sealed_handoff_fixture(vault_id.0, device_id.0, 4);
    client.import_verified_handoff(fixture.handoff).unwrap();
    let sender = TransferKeypair::generate().unwrap();
    let recipient = TransferKeypair::generate().unwrap();
    let context = EnrollmentContext {
        owner_transfer_public_key: sender.public_key(),
        recipient_transfer_public_key: recipient.public_key(),
        ..fixture.context
    };

    assert!(matches!(
        client.seal_phone_handoff(&sender, &context),
        Err(Error::KeysUnavailable)
    ));
}

#[test]
fn verified_handoff_for_a_foreign_vault_is_rejected_without_changing_key_state() {
    let directory = tempfile::TempDir::new().unwrap();
    let device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "foreign.db", VaultId::new(), device_id);
    let before = key_state(&client, 4);
    let foreign = sealed_handoff_fixture(Uuid::new_v4(), device_id.0, 4);

    assert!(matches!(
        client.import_verified_handoff(foreign.handoff),
        Err(Error::InvalidProfile)
    ));

    assert_eq!(key_state(&client, 4), before);
    assert!(client.key_status().unwrap().unlocked_epochs.is_empty());
    assert!(matches!(
        client.unlock(&foreign.profile, &foreign.header, HANDOFF_PASSPHRASE),
        Err(Error::InvalidProfile)
    ));
    assert_eq!(key_state(&client, 4), before);
}

#[test]
fn verified_handoff_conflicting_with_the_pinned_profile_leaves_no_trace() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "pinned.db", vault_id, device_id);
    let pinned = sealed_handoff_fixture(vault_id.0, device_id.0, 4);
    client.import_verified_handoff(pinned.handoff).unwrap();
    let before = key_state(&client, 4);
    assert_eq!(before.status.unlocked_epochs, vec![4]);
    assert!(before.cache.is_some());

    // A new salt gives a different profile for the same vault and epoch.
    let conflicting = sealed_handoff_fixture(vault_id.0, device_id.0, 4);
    assert_ne!(conflicting.profile, pinned.profile);

    assert!(matches!(
        client.import_verified_handoff(conflicting.handoff),
        Err(Error::InvalidProfile)
    ));

    assert_eq!(key_state(&client, 4), before);
    assert!(matches!(
        client.unlock(
            &conflicting.profile,
            &conflicting.header,
            HANDOFF_PASSPHRASE
        ),
        Err(Error::InvalidProfile)
    ));
    assert_eq!(key_state(&client, 4), before);
}

#[test]
fn verified_handoff_for_another_device_is_rejected_without_changing_key_state() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let client = handoff_test_client(&directory, "device.db", vault_id, DeviceId::new());
    let before = key_state(&client, 4);
    let other_device = sealed_handoff_fixture(vault_id.0, Uuid::new_v4(), 4);

    assert!(matches!(
        client.import_verified_handoff(other_device.handoff),
        Err(Error::IdentityMismatch)
    ));

    assert_eq!(key_state(&client, 4), before);
    assert!(client.key_status().unwrap().unlocked_epochs.is_empty());
}

#[test]
fn verified_unlock_seals_only_matching_phone_contexts_not_cached_keys() {
    use peppy_crypto::create_vault_check_header;
    use peppy_crypto::enrollment::{EnrollmentPurpose, EnrollmentRole, open_handoff};
    use peppy_crypto::profile_fingerprint_bytes;

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "seal.db", vault_id, device_id);
    let profile = KeyProfile::new(vault_id.0, 4).unwrap();
    let root = derive_root_key(HANDOFF_PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    client
        .unlock(&profile, &header, HANDOFF_PASSPHRASE)
        .unwrap();
    let sender = TransferKeypair::generate().unwrap();
    let recipient = TransferKeypair::generate().unwrap();
    let context = EnrollmentContext {
        purpose: EnrollmentPurpose::Phone,
        canonical_origin: "https://peppy.test".into(),
        vault_id: vault_id.0,
        fingerprint: profile_fingerprint_bytes(&profile).unwrap(),
        key_epoch: 4,
        enrollment_id: Uuid::new_v4(),
        server_nonce: [2; 32],
        owner_transfer_public_key: sender.public_key(),
        recipient_transfer_public_key: recipient.public_key(),
        recipient_signing_public_key: [3; 32],
        device_id: DeviceId::new().0,
        credential_digest: [4; 32],
        role: EnrollmentRole::Gateway,
    };

    let sealed = client.seal_phone_handoff(&sender, &context).unwrap();
    assert!(open_handoff(&recipient, &sender.public_key(), &context, &sealed).is_ok());
    let mut wrong_epoch = context.clone();
    wrong_epoch.key_epoch += 1;
    assert!(matches!(
        client.seal_phone_handoff(&sender, &wrong_epoch),
        Err(Error::InvalidProfile)
    ));
    let mut manual = context.clone();
    manual.purpose = EnrollmentPurpose::Manual;
    assert!(client.seal_phone_handoff(&sender, &manual).is_err());

    let cache = client.export_native_key_cache(4).unwrap();
    client.import_native_key_cache(&cache).unwrap();
    assert!(client.seal_phone_handoff(&sender, &context).is_ok());
    client.lock().unwrap().keys.clear();
    client.import_native_key_cache(&cache).unwrap();
    assert!(matches!(
        client.seal_phone_handoff(&sender, &context),
        Err(Error::KeysUnavailable)
    ));
}

#[test]
fn verified_owner_seals_only_matching_computer_contexts() {
    use peppy_crypto::create_vault_check_header;
    use peppy_crypto::enrollment::{EnrollmentPurpose, EnrollmentRole, open_handoff};
    use peppy_crypto::profile_fingerprint_bytes;

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let owner_device_id = DeviceId::new();
    let client = handoff_test_client(&directory, "computer-seal.db", vault_id, owner_device_id);
    let profile = KeyProfile::new(vault_id.0, 4).unwrap();
    let root = derive_root_key(HANDOFF_PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    client
        .unlock(&profile, &header, HANDOFF_PASSPHRASE)
        .unwrap();
    let sender = TransferKeypair::generate().unwrap();
    let recipient = TransferKeypair::generate().unwrap();
    let context = EnrollmentContext {
        purpose: EnrollmentPurpose::Computer,
        canonical_origin: "https://peppy.test".into(),
        vault_id: vault_id.0,
        fingerprint: profile_fingerprint_bytes(&profile).unwrap(),
        key_epoch: 4,
        enrollment_id: Uuid::new_v4(),
        server_nonce: [2; 32],
        owner_transfer_public_key: sender.public_key(),
        recipient_transfer_public_key: recipient.public_key(),
        recipient_signing_public_key: [3; 32],
        device_id: DeviceId::new().0,
        credential_digest: [4; 32],
        role: EnrollmentRole::Device,
    };

    let sealed = client.seal_computer_handoff(&sender, &context).unwrap();
    let handoff = open_handoff(&recipient, &sender.public_key(), &context, &sealed).unwrap();
    assert!(handoff.sign_admission_context(&context).is_ok());

    let mut wrong_purpose = context.clone();
    wrong_purpose.purpose = EnrollmentPurpose::Phone;
    assert!(matches!(
        client.seal_computer_handoff(&sender, &wrong_purpose),
        Err(Error::InvalidProfile)
    ));
    let mut wrong_role = context.clone();
    wrong_role.role = EnrollmentRole::Gateway;
    assert!(matches!(
        client.seal_computer_handoff(&sender, &wrong_role),
        Err(Error::InvalidProfile)
    ));
    let mut wrong_vault = context.clone();
    wrong_vault.vault_id = Uuid::new_v4();
    assert!(matches!(
        client.seal_computer_handoff(&sender, &wrong_vault),
        Err(Error::InvalidProfile)
    ));
    let mut wrong_profile = context.clone();
    wrong_profile.fingerprint[0] ^= 1;
    assert!(matches!(
        client.seal_computer_handoff(&sender, &wrong_profile),
        Err(Error::InvalidProfile)
    ));
    let mut missing_recipient = context.clone();
    missing_recipient.device_id = Uuid::nil();
    assert!(matches!(
        client.seal_computer_handoff(&sender, &missing_recipient),
        Err(Error::InvalidProfile)
    ));
}

#[test]
fn reopened_cache_only_client_cannot_seal_phone_or_computer_handoffs() {
    use peppy_crypto::create_vault_check_header;
    use peppy_crypto::enrollment::{EnrollmentPurpose, EnrollmentRole};
    use peppy_crypto::profile_fingerprint_bytes;

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let profile = KeyProfile::new(vault_id.0, 4).unwrap();
    let root = derive_root_key(HANDOFF_PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let source = handoff_test_client(&directory, "reopened-cache.db", vault_id, device_id);
    source
        .unlock(&profile, &header, HANDOFF_PASSPHRASE)
        .unwrap();
    let cache = source.export_native_key_cache(4).unwrap();
    drop(source);

    let cache_only = handoff_test_client(&directory, "reopened-cache.db", vault_id, device_id);
    cache_only.import_native_key_cache(&cache).unwrap();
    let sender = TransferKeypair::generate().unwrap();
    let recipient = TransferKeypair::generate().unwrap();
    let context = EnrollmentContext {
        purpose: EnrollmentPurpose::Phone,
        canonical_origin: "https://peppy.test".into(),
        vault_id: vault_id.0,
        fingerprint: profile_fingerprint_bytes(&profile).unwrap(),
        key_epoch: 4,
        enrollment_id: Uuid::new_v4(),
        server_nonce: [2; 32],
        owner_transfer_public_key: sender.public_key(),
        recipient_transfer_public_key: recipient.public_key(),
        recipient_signing_public_key: [3; 32],
        device_id: DeviceId::new().0,
        credential_digest: [4; 32],
        role: EnrollmentRole::Gateway,
    };

    assert!(matches!(
        cache_only.seal_phone_handoff(&sender, &context),
        Err(Error::KeysUnavailable)
    ));
    let computer_context = EnrollmentContext {
        purpose: EnrollmentPurpose::Computer,
        role: EnrollmentRole::Device,
        ..context
    };
    assert!(matches!(
        cache_only.seal_computer_handoff(&sender, &computer_context),
        Err(Error::KeysUnavailable)
    ));
}

#[test]
fn merged_conversation_readers_share_history_and_search() {
    use peppy_crypto::create_vault_check_header;

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("merged-readers.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[9; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let survivor = ConversationId::new();
    let source = ConversationId::new();
    let first = client
        .capture_incoming(IncomingSms {
            conversation_id: Some(survivor),
            sender_address: "+15555550100".into(),
            body: "needle first".into(),
            provider_message_id: Some("merged-first".into()),
            imported: false,
        })
        .unwrap();
    let second = client
        .capture_incoming(IncomingSms {
            conversation_id: Some(source),
            sender_address: "+15555550101".into(),
            body: "needle second".into(),
            provider_message_id: Some("merged-second".into()),
            imported: false,
        })
        .unwrap();
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
                params![source.to_string(), survivor.to_string()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE messages SET effective_conversation_id=? WHERE conversation_id=?",
                params![survivor.to_string(), source.to_string()],
            )
            .unwrap();
    }
    let conversations = client.list_conversations().unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].conversation_id, survivor);
    assert_eq!(client.unread_count(survivor).unwrap(), 2);
    assert_eq!(
        client
            .unread_message_batches_through(second.message_id)
            .unwrap()
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
        vec![first.message_id, second.message_id]
    );
    let page = client.messages_page(survivor, None, 1).unwrap();
    assert!(page.has_more);
    assert_eq!(
        page.messages[0].payload.record.message_id,
        second.message_id
    );
    let older = client
        .messages_page(survivor, Some(second.message_id), 1)
        .unwrap();
    assert_eq!(
        older.messages[0].payload.record.message_id,
        first.message_id
    );
    assert!(
        client
            .messages_belong_to_conversation(survivor, &[second.message_id])
            .unwrap()
    );
    assert_eq!(
        client
            .messages_since(survivor, first.message_id)
            .unwrap()
            .len(),
        2
    );
    let window = client
        .load_message_window(MessageWindowRequest::Around {
            conversation_id: survivor.to_string(),
            message_id: second.message_id.to_string(),
        })
        .unwrap();
    assert_eq!(window.messages.len(), 2);
    {
        let store = client.lock().unwrap();
        assert_eq!(
            conversation_match::conversation_for_recipients(&store.conn, &["+15555550101".into()])
                .unwrap(),
            Some(survivor),
        );
    }
    let search = client
        .search_local(LocalSearchRequest {
            query: "155555501".into(),
            kind: Some(SearchKind::Conversation),
            cursor: None,
            limit: Some(10),
        })
        .unwrap();
    assert!(
        matches!(search.items.as_slice(), [LocalSearchHit::Conversation { conversation_id, .. }] if conversation_id == &survivor.to_string())
    );
    let search = client
        .search_local(LocalSearchRequest {
            query: "needle".into(),
            kind: Some(SearchKind::Message),
            cursor: None,
            limit: Some(10),
        })
        .unwrap();
    assert_eq!(search.items.len(), 2);
    assert!(search.items.iter().all(|hit| matches!(hit, LocalSearchHit::Message { conversation_id, .. } if conversation_id == &survivor.to_string())));
}

#[test]
fn mark_read_batch_rolls_back_after_an_injected_second_read_state_failure() {
    use peppy_crypto::create_vault_check_header;

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("mark-all-read-rollback.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[9; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let first = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "first".into(),
            provider_message_id: Some("first".into()),
            imported: false,
        })
        .unwrap();
    client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "second".into(),
            provider_message_id: Some("second".into()),
            imported: false,
        })
        .unwrap();
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_second_read_state BEFORE INSERT ON outbox
                     WHEN NEW.plain LIKE '%read_state%'
                      AND (SELECT COUNT(*) FROM outbox WHERE plain LIKE '%read_state%') >= 1
                     BEGIN SELECT RAISE(ABORT, 'injected read-state failure'); END;",
            )
            .unwrap();
    }

    let batch = client.unread_message_batches().unwrap().remove(0);
    assert_eq!(client.mark_read_batch(&batch), Err(Error::Database));
    assert_eq!(client.unread_count(first.conversation_id).unwrap(), 2);
    let store = client.lock().unwrap();
    assert_eq!(
        store
            .conn
            .query_row("SELECT COUNT(*) FROM seen_messages", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE plain LIKE '%read_state%'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
}

#[test]
fn mark_read_batch_failure_keeps_earlier_batches_committed_for_explicit_retry() {
    use peppy_crypto::create_vault_check_header;

    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("mark-read-batch-retry.db"),
            vault_id,
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[9; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    let mut conversation_id = None;
    for index in 0..=READ_STATE_BATCH_SIZE {
        let captured = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "message".into(),
                provider_message_id: Some(format!("message-{index}")),
                imported: false,
            })
            .unwrap();
        conversation_id = Some(captured.conversation_id);
    }
    let batches = client.unread_message_batches().unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(
        client.mark_read_batch(&batches[0]).unwrap(),
        READ_STATE_BATCH_SIZE as u64
    );
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_read_state BEFORE INSERT ON outbox
                     WHEN NEW.plain LIKE '%read_state%'
                     BEGIN SELECT RAISE(ABORT, 'injected read-state failure'); END;",
            )
            .unwrap();
    }
    assert_eq!(client.mark_read_batch(&batches[1]), Err(Error::Database));
    assert_eq!(client.unread_count(conversation_id.unwrap()).unwrap(), 1);
    {
        let store = client.lock().unwrap();
        store
            .conn
            .execute_batch("DROP TRIGGER fail_read_state;")
            .unwrap();
    }

    let retry = client.unread_message_batches().unwrap();
    assert_eq!(retry.len(), 1);
    assert_eq!(client.mark_read_batch(&retry[0]).unwrap(), 1);
    assert!(client.unread_message_batches().unwrap().is_empty());
}

#[test]
fn isolated_snapshot_rcs_rows_do_not_starve_actionable_journal_query() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    install_snapshot_apply_index(&conn).unwrap();
    conn.execute_batch(&format!(
            "WITH RECURSIVE held(cursor) AS (VALUES(1) UNION ALL SELECT cursor+1 FROM held WHERE cursor<1000)
             INSERT INTO journal(cursor,key_epoch,wire,status,reason)
             SELECT cursor,1,X'01','pending','{}' FROM held;
             INSERT INTO journal(cursor,key_epoch,wire,status,reason) VALUES(1001,1,X'02','pending',NULL);",
            snapshot_projection::RCS_ISOLATED_REASON
        ))
        .unwrap();
    let cursor: i64 = conn
            .query_row(
                "SELECT cursor FROM journal INDEXED BY journal_apply_eligible WHERE status='pending' AND reason IS NOT 'snapshot_rcs_isolated' AND key_epoch=1 ORDER BY cursor LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(cursor, 1001);
    let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT cursor FROM journal INDEXED BY journal_apply_eligible WHERE status='pending' AND reason IS NOT 'snapshot_rcs_isolated' AND key_epoch=1 ORDER BY cursor LIMIT 1",
                [],
                |row| row.get(3),
        )
        .unwrap();
    assert!(plan.contains("journal_apply_eligible"), "{plan}");
}

#[test]
fn migration_50_resumes_and_promotes_an_authentic_v45_preference_projection() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let source_config = ClientConfig {
        database_path: directory.path().join("v45-preference-source.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let lower_config = ClientConfig {
        database_path: directory.path().join("v45-preference-lower.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let target_config = ClientConfig {
        database_path: directory.path().join("v45-preference-target.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let key = || DatabaseKey::new(&[46; 32]).unwrap();
    let source = Client::open(source_config.clone(), key()).unwrap();
    let lower = Client::open(lower_config, key()).unwrap();
    let target = Client::open(target_config.clone(), key()).unwrap();
    for client in [&source, &lower, &target] {
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        client.set_server_compaction_state(true, true).unwrap();
    }
    target
        .set_notification_preferences(NotificationPreferences {
            show_source: true,
            preview: NotificationPreview::Hidden,
            ..Default::default()
        })
        .unwrap();
    source
        .set_notification_preferences(NotificationPreferences {
            preview: NotificationPreview::Hidden,
            ..Default::default()
        })
        .unwrap();
    source
        .set_notification_preferences(NotificationPreferences {
            message_banners: false,
            mirrored_banners: true,
            preview: NotificationPreview::Hidden,
            mute_with_heads: false,
            show_source: true,
        })
        .unwrap();
    lower
        .set_notification_preferences(NotificationPreferences {
            message_banners: true,
            mirrored_banners: false,
            preview: NotificationPreview::Hidden,
            mute_with_heads: true,
            show_source: false,
        })
        .unwrap();
    let mut legacy = source.pending_outbox().unwrap().pop().unwrap();
    let lower_event = lower.pending_outbox().unwrap().pop().unwrap();
    let mut payload = serde_json::to_value(PrivatePayload::NotificationPreferences {
        preferences: NotificationPreferences {
            message_banners: false,
            mirrored_banners: true,
            preview: NotificationPreview::Hidden,
            mute_with_heads: false,
            show_source: true,
        },
        logical_revision: 3,
        writer_device_id: source_config.device_id.to_string(),
    })
    .unwrap();
    let payload_object = payload.as_object_mut().unwrap();
    payload_object["preferences"]
        .as_object_mut()
        .unwrap()
        .remove("showSource");
    payload_object.insert(
        "compaction".into(),
        serde_json::to_value(legacy.compaction.as_ref().unwrap()).unwrap(),
    );
    let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
    let encrypted = encrypt(
        &event_key,
        &legacy.aad_bytes().unwrap(),
        &serde_json::to_vec(&payload).unwrap(),
    )
    .unwrap();
    legacy.ciphertext = seal_frame(&encrypted);

    let session = target
        .begin_snapshot_with_compaction(Cursor(2), 2, SnapshotPurpose::Resync, Some(45))
        .unwrap();
    let appended = target
        .append_snapshot_page(
            session.generation,
            &[
                SnapshotRecord {
                    cursor: Cursor(1),
                    envelope: legacy.clone(),
                },
                SnapshotRecord {
                    cursor: Cursor(2),
                    envelope: lower_event,
                },
            ],
        )
        .unwrap();
    assert_eq!(
        appended,
        SnapshotProgress {
            generation: session.generation,
            high_water: Cursor(2),
            expected_records: 2,
            received_records: 2,
            last_cursor: Cursor(2),
            server_compaction_generation: Some(45),
            manifest: false,
        }
    );
    target.finish_snapshot(session.generation).unwrap();
    for _ in 0..4 {
        target.apply_pending(1).unwrap();
        let store = target.lock().unwrap();
        let populated: bool = store
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM projection_notification_preferences WHERE generation=?)",
                    [i64::try_from(session.generation).unwrap()],
                    |row| row.get(0),
                )
                .unwrap();
        drop(store);
        if populated {
            break;
        }
    }
    let expected_provenance = (
        false,
        3,
        source_config.device_id.to_string(),
        source_config.device_id.to_string(),
        i64::try_from(legacy.producer_sequence.0).unwrap(),
    );
    {
        let store = target.lock().unwrap();
        let staged: (bool, i64, String, String, i64, String) = store
                .conn
                .query_row(
                    "SELECT show_source,logical_revision,writer_device_id,producer_device_id,source_sequence,state FROM projection_notification_preferences JOIN projection_generations USING(generation) WHERE generation=?",
                    [i64::try_from(session.generation).unwrap()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                )
                .unwrap();
        assert_eq!(
            staged,
            (
                expected_provenance.0,
                expected_provenance.1,
                expected_provenance.2.clone(),
                expected_provenance.3.clone(),
                expected_provenance.4,
                "staging".into(),
            )
        );
        drop_post_v45_objects(&store.conn);
        store
            .conn
            .execute_batch(
                "ALTER TABLE notification_preferences DROP COLUMN show_source;
                     ALTER TABLE projection_notification_preferences DROP COLUMN show_source;
                     UPDATE schema_meta SET version=45;",
            )
            .unwrap();
    }
    drop(target);

    let upgraded = Client::open(target_config.clone(), key()).unwrap();
    upgraded
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    {
        let store = upgraded.lock().unwrap();
        let migrated: (bool, i64, String, String, i64, String) = store
                .conn
                .query_row(
                    "SELECT show_source,logical_revision,writer_device_id,producer_device_id,source_sequence,state FROM projection_notification_preferences JOIN projection_generations USING(generation) WHERE generation=?",
                    [i64::try_from(session.generation).unwrap()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                )
                .unwrap();
        assert_eq!(
            migrated,
            (
                expected_provenance.0,
                expected_provenance.1,
                expected_provenance.2.clone(),
                expected_provenance.3.clone(),
                expected_provenance.4,
                "staging".into(),
            )
        );
    }
    loop {
        let report = upgraded.apply_pending(10).unwrap();
        if report.applied + report.drained + report.quarantined + report.superseded == 0
            && report.snapshot_remaining == 0
        {
            break;
        }
    }
    assert_eq!(
        upgraded.snapshot_projection_status().unwrap().unwrap(),
        SnapshotProjectionStatus {
            generation: session.generation,
            high_water: Cursor(2),
            state: SnapshotProjectionState::Promoted,
            reason: None,
        }
    );
    assert_eq!(
        upgraded.notification_preferences().unwrap(),
        Some(NotificationPreferences {
            message_banners: false,
            mirrored_banners: true,
            preview: NotificationPreview::Hidden,
            mute_with_heads: false,
            show_source: false,
        })
    );
    let store = upgraded.lock().unwrap();
    let provenance: (i64, String, String, i64) = store
            .conn
            .query_row(
                "SELECT logical_revision,writer_device_id,producer_device_id,source_sequence FROM notification_preferences WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
    assert_eq!(
        provenance,
        (
            expected_provenance.1,
            expected_provenance.2,
            expected_provenance.3,
            expected_provenance.4,
        )
    );
    drop(store);
    drop(upgraded);
    Client::open(target_config, key()).unwrap();
}

#[test]
fn installed_rcs_identity_key_matches_independent_known_answer() {
    use sha2::{Digest, Sha256};

    let directory = tempfile::tempdir().unwrap();
    let vault = VaultId(Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());
    let operation = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
    let owner = Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap();
    let scope = Uuid::parse_str("44444444-4444-4444-4444-444444444444").unwrap();
    let config = ClientConfig {
        database_path: directory.path().join("rcs-identity-vector.db"),
        vault_id: vault,
        device_id: DeviceId(owner),
    };
    let client = Client::open(config, DatabaseKey::new(&[42; 32]).unwrap()).unwrap();
    let seed: Vec<u8> = (0_u8..32).collect();
    let mut commitment = Sha256::new();
    commitment.update(b"peppy-vault-identity-commitment-v1\0");
    commitment.update(1_u16.to_be_bytes());
    commitment.update(vault.0.as_bytes());
    commitment.update(&seed);
    let mut protected = Vec::new();
    protected.extend_from_slice(b"peppy-vault-identity-anchor-v1\0");
    protected.extend_from_slice(&1_u16.to_be_bytes());
    protected.extend_from_slice(&1_u16.to_be_bytes());
    protected.extend_from_slice(vault.0.as_bytes());
    protected.extend_from_slice(operation.as_bytes());
    protected.extend_from_slice(owner.as_bytes());
    protected.extend_from_slice(&seed);
    protected.extend_from_slice(&commitment.finalize());
    let mut pin = Sha256::new();
    pin.update(b"peppy-vault-identity-anchor-pin-v1\0");
    pin.update(&protected);
    {
        let store = client.lock().unwrap();
        store.conn.execute(
                "INSERT INTO vault_identity_state(id,state,operation_id,key_epoch,profile_fingerprint,pin,conflict_evidence,updated_at_ms) VALUES(1,'accepted',?,1,?, ?,NULL,0)",
                params![operation.to_string(), "a".repeat(64), pin.finalize().as_slice()],
            ).unwrap();
    }
    client
        .restore_vault_identity_from_protected(protected)
        .unwrap();
    let store = client.lock().unwrap();
    let identity = vault_identity::rcs_identity_key(&store)
        .unwrap()
        .message_identity(scope, "conversation", "message")
        .unwrap();
    assert_eq!(
        identity.digest(),
        &[
            0x50, 0xb7, 0x5d, 0x0e, 0x70, 0x48, 0x68, 0xef, 0x17, 0x89, 0x77, 0xa2, 0xa6, 0xe8,
            0xf5, 0xe2, 0xab, 0xda, 0xb3, 0xe9, 0xe6, 0xc1, 0x8b, 0x3d, 0x69, 0xd0, 0xac, 0xa8,
            0xf0, 0xb5, 0x4e, 0x51,
        ]
    );
}
