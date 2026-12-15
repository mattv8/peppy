//! RCS read-state sync through the real receive, marker, reopen and epoch paths.

use crate::common::*;
use rusqlite::{Connection, params};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const GOOGLE_CONVERSATION: &str = "google-conversation";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn sqlcipher(config: &ClientConfig) -> Connection {
    let connection = Connection::open(&config.database_path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();
    connection
}

fn enable_phone_read(client: &Client, enabled: bool) {
    let mut settings = client.gateway_settings().unwrap();
    settings.phone_read_enabled = enabled;
    client.set_gateway_settings(settings).unwrap();
}

/// Links the gateway: the RCS link is linked, but no chat is claimed yet.
fn link_gateway(client: &Client, config: &ClientConfig) {
    let observed_at_ms = now_ms();
    client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(observed_at_ms),
            },
            &[],
            observed_at_ms,
        )
        .unwrap();
    client
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Linked,
            true,
            true,
            true,
            observed_at_ms,
            observed_at_ms,
        )
        .unwrap();
}

/// Claims `conversation` as the link-owned 1:1 lane for `GOOGLE_CONVERSATION`.
fn claim_lane(client: &Client, config: &ClientConfig, conversation: ConversationId) -> u64 {
    let generation = client
        .begin_rcs_link_ownership(conversation, 0)
        .unwrap()
        .ownership_generation;
    let connection = sqlcipher(config);
    connection
        .execute(
            "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code)
             VALUES(?,?,'one_to_one',2,zeroblob(32),1,?,NULL,NULL)",
            params![conversation.to_string(), GOOGLE_CONVERSATION, now_ms()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO metadata(k,v) VALUES(?,?)",
            params![
                format!("rcs_link_owner_google:{conversation}"),
                GOOGLE_CONVERSATION
            ],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO metadata(k,v) VALUES(?,'1')",
            params![format!("rcs_receive_guarded:{conversation}")],
        )
        .unwrap();
    generation
}

/// Links the gateway and claims `conversation` as its lane.
fn link_lane(client: &Client, config: &ClientConfig, conversation: ConversationId) -> u64 {
    link_gateway(client, config);
    claim_lane(client, config, conversation)
}

fn ingest(
    client: &Client,
    conversation: ConversationId,
    generation: u64,
    google_message_id: &str,
    sent_at_ms: i64,
) {
    let outcome = client
        .ingest_rcs_receive_observation_replying(
            conversation,
            generation,
            RcsProjectedRecord {
                google_message_id: google_message_id.into(),
                google_conversation_id: GOOGLE_CONVERSATION.into(),
                direction: Direction::Incoming,
                body: format!("body-{google_message_id}"),
                sent_at_ms: Some(sent_at_ms),
                tmp_id: None,
                rcs_reported: false,
                e2ee_reported: None,
                alternate_message_ids: Vec::new(),
                attachments: Vec::new(),
            },
            None,
            RcsObservationProvenance::Live,
            None,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Inserted);
}

fn stored(client: &Client, conversation: ConversationId, google_message_id: &str) -> MessageId {
    let body = format!("body-{google_message_id}");
    client
        .messages(conversation)
        .unwrap()
        .into_iter()
        .find(|message| message.payload.body == body)
        .unwrap()
        .payload
        .record
        .message_id
}

fn seen(config: &ClientConfig, google_message_id: &str) -> i64 {
    sqlcipher(config)
        .query_row(
            "SELECT m.seen FROM rcs_message_identities i JOIN messages m ON m.id=i.message_id WHERE i.google_message_id=?",
            [google_message_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn read_state_count(client: &Client, vault: &Vault, message_id: MessageId) -> usize {
    decrypted_outbox(client, vault)
        .iter()
        .filter(|value| {
            value["kind"] == "read_state" && value["message_id"] == message_id.to_string()
        })
        .count()
}

fn effect_count(config: &ClientConfig) -> i64 {
    sqlcipher(config)
        .query_row("SELECT COUNT(*) FROM rcs_read_effects", [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn unclaimed_count(config: &ClientConfig) -> i64 {
    sqlcipher(config)
        .query_row(
            "SELECT COUNT(*) FROM rcs_read_watermarks WHERE lane_conversation_id=''",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn ingest_marks_a_chat_read_up_to_its_watermark_and_queues_one_read_state() {
    let directory = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "gateway", &vault);
    let client = unlocked(&config, &vault);
    enable_phone_read(&client, true);
    let conversation = ConversationId::new();
    let generation = link_lane(&client, &config, conversation);
    client
        .apply_rcs_read_markers(&[RcsReadMarker {
            google_conversation_id: GOOGLE_CONVERSATION.into(),
            read_through_ms: 1_000,
        }])
        .unwrap();

    ingest(&client, conversation, generation, "at-watermark", 1_000);
    ingest(&client, conversation, generation, "before-watermark", 900);
    ingest(&client, conversation, generation, "after-watermark", 1_001);
    assert_eq!(seen(&config, "at-watermark"), 1);
    assert_eq!(seen(&config, "before-watermark"), 1);
    assert_eq!(seen(&config, "after-watermark"), 0);
    for google in ["at-watermark", "before-watermark"] {
        let message = stored(&client, conversation, google);
        assert_eq!(read_state_count(&client, &vault, message), 1, "{google}");
    }
    let after = stored(&client, conversation, "after-watermark");
    assert_eq!(read_state_count(&client, &vault, after), 0);

    enable_phone_read(&client, false);
    ingest(&client, conversation, generation, "gate-off", 900);
    assert_eq!(seen(&config, "gate-off"), 0);

    enable_phone_read(&client, true);
    sqlcipher(&config)
        .execute(
            "UPDATE rcs_read_watermarks SET ownership_generation=ownership_generation+1",
            [],
        )
        .unwrap();
    ingest(&client, conversation, generation, "stale-generation", 900);
    assert_eq!(seen(&config, "stale-generation"), 0);
    assert_eq!(effect_count(&config), 0);
}

#[test]
fn marker_for_an_unowned_chat_is_kept_until_the_chat_is_claimed() {
    let directory = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "unowned", &vault);
    let client = unlocked(&config, &vault);
    enable_phone_read(&client, true);
    link_gateway(&client, &config);
    assert_eq!(
        client
            .apply_rcs_read_markers(&[RcsReadMarker {
                google_conversation_id: GOOGLE_CONVERSATION.into(),
                read_through_ms: 1_000,
            }])
            .unwrap(),
        RcsReadMarkerReport {
            marked: 0,
            more: false,
            accepted: true
        }
    );
    assert_eq!(unclaimed_count(&config), 1);

    let conversation = ConversationId::new();
    let generation = claim_lane(&client, &config, conversation);
    ingest(&client, conversation, generation, "at-marker", 1_000);
    assert_eq!(seen(&config, "at-marker"), 1);
    ingest(&client, conversation, generation, "after-marker", 1_001);
    assert_eq!(seen(&config, "after-marker"), 0);
    assert_eq!(unclaimed_count(&config), 0);
}

#[test]
fn reopening_recreates_read_storage_and_the_public_calls_work() {
    let directory = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "reopen", &vault);
    let conversation = ConversationId::new();
    {
        let client = unlocked(&config, &vault);
        enable_phone_read(&client, true);
        let generation = link_lane(&client, &config, conversation);
        ingest(&client, conversation, generation, "held", 5_000);
    }
    sqlcipher(&config)
        .execute_batch(
            "DROP TABLE rcs_read_effects;
             DROP TABLE rcs_read_watermarks;
             DROP INDEX rcs_message_identities_google_conversation;
             DROP INDEX messages_rcs_read_unseen_lane;
             DROP INDEX messages_rcs_read_unseen_effective;",
        )
        .unwrap();

    let client = unlocked(&config, &vault);
    for name in [
        "rcs_read_effects",
        "rcs_read_watermarks",
        "rcs_message_identities_google_conversation",
        "messages_rcs_read_unseen_lane",
        "messages_rcs_read_unseen_effective",
    ] {
        let exists: bool = sqlcipher(&config)
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert!(exists, "{name}");
    }
    let now = now_ms();
    assert!(client.pending_rcs_read_effects(now, 16).unwrap().is_empty());
    assert_eq!(
        client.apply_rcs_read_markers(&[]).unwrap(),
        RcsReadMarkerReport {
            marked: 0,
            more: false,
            accepted: true
        }
    );
    let held = stored(&client, conversation, "held");
    assert!(client.mark_seen(held).unwrap());
    assert_eq!(
        client
            .pending_rcs_read_effects(now, 16)
            .unwrap()
            .into_iter()
            .map(|effect| effect.google_conversation_id)
            .collect::<Vec<_>>(),
        vec![GOOGLE_CONVERSATION.to_owned()]
    );
    let decision = client
        .begin_rcs_read_attempt(GOOGLE_CONVERSATION, now)
        .unwrap();
    let RcsReadAttemptDecision::Permit {
        accepted_latest_ids,
        attempt_token,
        ..
    } = decision
    else {
        panic!("permit, got {decision:?}")
    };
    assert_eq!(accepted_latest_ids, vec!["held".to_owned()]);
    client
        .finish_rcs_read_attempt(GOOGLE_CONVERSATION, attempt_token, RcsReadOutcome::Marked)
        .unwrap();
    assert_eq!(effect_count(&config), 0);
}

#[test]
fn read_state_from_a_retired_epoch_marks_a_link_message_seen_without_an_effect() {
    let directory = TempDir::new().unwrap();
    let epoch1 = Vault::new();
    let epoch2 = Vault::epoch(epoch1.id, 2);
    let gateway_config = config(&directory, "gateway", &epoch1);
    let gateway = unlocked(&gateway_config, &epoch1);
    let desktop = unlocked(&config(&directory, "desktop", &epoch1), &epoch1);
    enable_phone_read(&gateway, true);
    let conversation = ConversationId::new();
    let generation = link_lane(&gateway, &gateway_config, conversation);
    ingest(&gateway, conversation, generation, "retired", now_ms());
    let message = stored(&gateway, conversation, "retired");
    let mut server = Server::default();
    server.upload(&gateway);
    server.sync(&desktop);
    assert!(desktop.mark_seen(message).unwrap());
    server.upload(&desktop);

    gateway
        .unlock(&epoch2.profile, &epoch2.header, PASSPHRASE)
        .unwrap();
    gateway.activate_epoch(2).unwrap();
    server.sync(&gateway);

    assert_eq!(seen(&gateway_config, "retired"), 1);
    assert_eq!(effect_count(&gateway_config), 0);
    assert!(
        gateway
            .pending_rcs_read_effects(now_ms(), 16)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn ingest_after_an_expired_unclaimed_marker_does_not_mark_seen() {
    let directory = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "expired", &vault);
    let client = unlocked(&config, &vault);
    enable_phone_read(&client, true);
    link_gateway(&client, &config);
    client
        .apply_rcs_read_markers(&[RcsReadMarker {
            google_conversation_id: GOOGLE_CONVERSATION.into(),
            read_through_ms: 1_000,
        }])
        .unwrap();
    assert_eq!(unclaimed_count(&config), 1);
    sqlcipher(&config)
        .execute("UPDATE rcs_read_watermarks SET updated_at_ms=1", [])
        .unwrap();
    let conversation = ConversationId::new();
    let generation = claim_lane(&client, &config, conversation);
    ingest(&client, conversation, generation, "late", 500);
    assert_eq!(seen(&config, "late"), 0);
    assert_eq!(unclaimed_count(&config), 0);
}
