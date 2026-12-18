//! Group receive, history recovery, provider-row ownership, and typing roster (M4 C5).
#[path = "common/mod.rs"]
mod common;

use common::*;
use peppy_protocol::{GatewayRoute, TypingOriginV2, TypingStateV2};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const GOOGLE: &str = "g-weekend";
// Valid numbers: provider-row routing canonicalises with libphonenumber, which rejects `555`.
const SELF: &str = "+14155550100";
const ALEX: &str = "+14155552671";
const SAM: &str = "+14155552672";
const LEE: &str = "+14155552673";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn sqlcipher(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

fn publish_current_gateway(client: &Client, config: &ClientConfig) {
    let now = now_ms();
    client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[],
            now,
        )
        .unwrap();
}

/// Mirrors the 1:1 receive fixture: a linked lifecycle and a mapping context for this gateway.
fn authorize_local_link_gateway(client: &Client, config: &ClientConfig) {
    let now = now_ms();
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    sqlcipher(&config.database_path)
        .execute(
            "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            [json!({
                "link_generation": 1,
                "session_generation": 1,
                "context_revision": 1,
                "link_state": 0,
            })
            .to_string()],
        )
        .unwrap();
}

fn participant(number: &str, is_self: bool) -> Value {
    json!({
        "participant_id": format!("p-{number}"),
        "identifier_type": 1,
        "raw_number": number,
        "formatted_number": number,
        "participant_id_present": true,
        "number_present": true,
        "visible": true,
        "self": is_self,
        "canonical_address": number,
        "canonical_address_present": true,
        "display_name": "",
    })
}

/// Google's view of the group `GOOGLE`: this gateway plus the given visible non-self numbers.
fn group(others: &[&str], last_message_ms: i64) -> Value {
    let mut participants = vec![participant(SELF, true)];
    participants.extend(others.iter().map(|number| participant(number, false)));
    json!({
        "google_conversation_id": GOOGLE,
        "conversation_type": 2,
        "conversation_status": 1,
        "classification": "eligible",
        "group": true,
        "visible_non_self_count": others.len(),
        "last_message_ms": last_message_ms,
        "participants": participants,
        "name": "Weekend",
        "is_group_chat": true,
        "read_only": false,
        "invisible_participant_count": 0,
        "member_digest": format!("digest-{}", others.len()),
    })
}

fn snapshot(revision: u64, conversations: Vec<Value>) -> String {
    json!({
        "code": "conversation_candidate_snapshot",
        "snapshot_token": format!("1:2:{revision}"),
        "generation": 1,
        "stream_epoch": 2,
        "revision": revision,
        "run_incarnation": "run",
        "pairing_evidence_id": "pairing",
        "complete": true,
        "conversations": conversations,
    })
    .to_string()
}

/// A linked gateway whose snapshot proves the group `GOOGLE` with `others`.
fn linked_group(others: &[&str]) -> (tempfile::TempDir, Client, ClientConfig, RcsReceiveContext) {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-group-receive", &vault);
    let client = unlocked(&config, &vault);
    publish_current_gateway(&client, &config);
    authorize_local_link_gateway(&client, &config);
    let now = now_ms();
    client
        .ingest_group_candidates(&snapshot(1, vec![group(others, now)]), now)
        .unwrap();
    let context = client.rcs_receive_context(GOOGLE).unwrap().unwrap();
    (directory, client, config, context)
}

fn incoming(google_message_id: &str, body: &str) -> RcsProjectedRecord {
    RcsProjectedRecord {
        google_message_id: google_message_id.into(),
        google_conversation_id: GOOGLE.into(),
        direction: Direction::Incoming,
        body: body.into(),
        sent_at_ms: Some(now_ms()),
        tmp_id: None,
        rcs_reported: true,
        e2ee_reported: None,
        alternate_message_ids: Vec::new(),
        attachments: Vec::new(),
    }
}

fn restricted_text_row(row_id: i64, addresses: &[&str], observed_at_ms: i64) -> RcsProviderRow {
    RcsProviderRow {
        provider_row_id: row_id,
        provider_thread_id: 7,
        provider_type: 2,
        observed_at_ms,
        transaction_id: None,
        addresses: addresses.iter().map(|a| a.to_string()).collect(),
        restricted: true,
        text_only: true,
    }
}

fn mirrored_group_input(row: &str, mirror: &str) -> MmsAcquisitionInput {
    MmsAcquisitionInput {
        source: MmsSource {
            source_generation: "generation".into(),
            subscription_id: "sim".into(),
            provider_message_id: row.into(),
            provider_thread_id: Some("thread".into()),
        },
        direction: Direction::Incoming,
        sender_address: Some(ALEX.into()),
        recipients: vec![ALEX.into(), SAM.into(), SELF.into()],
        subject: None,
        body: char::from(b'x').to_string(),
        imported: false,
        observed_at_ms: now_ms(),
        provider_read: None,
        transaction_id: Some(mirrored_group_transaction_id(mirror)),
    }
}

#[test]
fn mirrored_group_capture_uses_linked_roster() {
    let others = (0..11)
        .map(|offset| format!("+141555526{:02}", 71 + offset))
        .collect::<Vec<_>>();
    let roster = others.iter().map(String::as_str).collect::<Vec<_>>();
    let (_directory, client, _config, context) = linked_group(&roster);
    client.set_mms_own_address("sim", SELF).unwrap();
    let mut row = mirrored_group_input("row", &"a".repeat(36));
    row.sender_address = Some(others[0].clone());
    row.recipients = others.clone();
    row.recipients.push(SELF.into());
    let acquisition = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(acquisition.state, MmsAcquisitionState::Pending);
    assert_eq!(acquisition.conversation_id, context.conversation_id);
    let captured = client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(!captured.duplicate);
    assert_eq!(client.messages(context.conversation_id).unwrap().len(), 1);
}

#[test]
fn accepted_risk_same_roster_unlinked_chat_uses_linked_chat() {
    use base64::Engine;
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let now = now_ms();
    let mut other_chat = group(&[ALEX, SAM], now - 3_600_000);
    other_chat["google_conversation_id"] = json!("other-chat");
    client
        .ingest_group_candidates(
            &snapshot(2, vec![group(&[ALEX, SAM], now), other_chat]),
            now,
        )
        .unwrap();
    let db = sqlcipher(&config.database_path);
    let mappings: i64 = db
        .query_row("SELECT COUNT(*) FROM rcs_group_mapping", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(mappings, 1);
    let mut row = mirrored_group_input("row", &"a".repeat(36));
    let encoded = row
        .transaction_id
        .as_ref()
        .unwrap()
        .strip_prefix("proto:")
        .unwrap();
    let mut bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap();
    let offset = bytes
        .windows(36)
        .position(|window| window == [b'b'; 36])
        .unwrap();
    bytes[offset] = b'd';
    row.transaction_id = Some(format!(
        "proto:{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ));
    let acquisition = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(acquisition.conversation_id, context.conversation_id);
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert_eq!(client.messages(context.conversation_id).unwrap().len(), 1);
}

#[test]
fn rejected_group_row_does_not_bind_thread() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let mut rejected = mirrored_group_input("rejected", &"a".repeat(36));
    rejected.transaction_id = Some("x".repeat(1025));
    let first = client.begin_mms_acquisition(rejected).unwrap();
    assert_eq!(first.state, MmsAcquisitionState::Unavailable);
    let conn = sqlcipher(&config.database_path);
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM mms_thread_conversations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
    let valid = client
        .begin_mms_acquisition(mirrored_group_input("valid", &"a".repeat(36)))
        .unwrap();
    assert_eq!(valid.conversation_id, context.conversation_id);
    let mapped: String = conn
        .query_row(
            "SELECT conversation_id FROM mms_thread_conversations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mapped, context.conversation_id.to_string());
}

#[test]
fn oversized_proto_transaction_is_unavailable_without_binding_thread() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let mut row = mirrored_group_input("rejected-proto", &"a".repeat(36));
    row.transaction_id = Some(format!("proto:{}", "a".repeat(1024)));
    let acquisition = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(acquisition.state, MmsAcquisitionState::Unavailable);
    assert_eq!(
        acquisition.reason.as_deref(),
        Some("provider metadata unavailable")
    );
    assert_ne!(acquisition.conversation_id, context.conversation_id);
    let db = sqlcipher(&config.database_path);
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM mms_thread_conversations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn mirrored_group_overrides_existing_thread_mapping() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let mut carrier = mirrored_group_input("carrier", &"a".repeat(36));
    carrier.transaction_id = None;
    carrier.recipients = vec![LEE.into()];
    let prior = client.begin_mms_acquisition(carrier).unwrap();
    assert_ne!(prior.conversation_id, context.conversation_id);
    client
        .complete_mms_acquisition(&prior.acquisition_id)
        .unwrap();
    let mut row = mirrored_group_input("valid", &"a".repeat(36));
    row.transaction_id = Some(mirrored_transaction_id(&"a".repeat(36)));
    let valid = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(valid.conversation_id, context.conversation_id);
    client
        .complete_mms_acquisition(&valid.acquisition_id)
        .unwrap();
    let db = sqlcipher(&config.database_path);
    let mapping: String = db
        .query_row(
            "SELECT conversation_id FROM mms_thread_conversations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mapping, prior.conversation_id.to_string());
    let mut later = mirrored_group_input("later", &"a".repeat(36));
    later.transaction_id = None;
    let later = client.begin_mms_acquisition(later).unwrap();
    assert_eq!(later.conversation_id, prior.conversation_id);
    let captured = client
        .complete_mms_acquisition(&later.acquisition_id)
        .unwrap();
    assert_eq!(captured.conversation_id, prior.conversation_id);
    assert_eq!(client.messages(prior.conversation_id).unwrap().len(), 2);
    assert_eq!(client.messages(context.conversation_id).unwrap().len(), 1);
}

#[test]
fn mirrored_group_keeps_preexisting_empty_thread_mapping() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let db = sqlcipher(&config.database_path);
    let orphan = ConversationId::new();
    db.execute("INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)", rusqlite::params![config.device_id.to_string(), "generation", "sim", "thread", orphan.to_string()]).unwrap();
    let acquisition = client
        .begin_mms_acquisition(mirrored_group_input("row", &"a".repeat(36)))
        .unwrap();
    assert_eq!(acquisition.conversation_id, context.conversation_id);
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    let mapping: String = db
        .query_row(
            "SELECT conversation_id FROM mms_thread_conversations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mapping, orphan.to_string());
    assert!(client.messages(orphan).unwrap().is_empty());
    assert_eq!(client.messages(context.conversation_id).unwrap().len(), 1);
}

#[test]
fn national_number_mirror_routes_to_group_and_deduplicates() {
    use base64::Engine;

    let alex = "+13852120289";
    let sam = "+13852120290";
    let (_directory, client, config, context) = linked_group(&[alex, sam]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let db = sqlcipher(&config.database_path);
    db.execute(
        "INSERT INTO contact_books(id,owner_device_id,generation,state,body,forgotten) VALUES(?,?,1,'active',?,0)",
        rusqlite::params![ConversationId::new().to_string(), config.device_id.to_string(), r#"{"region":"US"}"#],
    ).unwrap();
    let id = "national-message";
    assert_eq!(
        client
            .ingest_rcs_receive_observation(
                context.conversation_id,
                context.ownership_generation,
                incoming(id, "x"),
                Some(RcsGroupSender::Address(alex.into())),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
    fn field(number: u8, value: &[u8]) -> Vec<u8> {
        let mut bytes = vec![number << 3 | 2, value.len() as u8];
        bytes.extend_from_slice(value);
        bytes
    }
    let mut inner = vec![0x08, 0x96, 0x01];
    inner.extend(field(5, id.as_bytes()));
    let identity = field(2, &inner);
    let mut envelope = field(1, b"com.google.android.apps.messaging.");
    envelope.extend(field(2, &identity));
    let mut row = mirrored_group_input("national-row", id);
    row.sender_address = Some("(385) 212-0289".into());
    row.recipients = vec!["3852120289".into(), "3852120290".into(), SELF.into()];
    row.transaction_id = Some(format!(
        "proto:{}",
        base64::engine::general_purpose::STANDARD.encode(field(1, &envelope))
    ));
    let acquisition = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(acquisition.conversation_id, context.conversation_id);
    let captured = client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(captured.duplicate);
    assert_eq!(client.messages(context.conversation_id).unwrap().len(), 1);
}

#[test]
fn restricted_national_numbers_without_region_do_not_match_group() {
    let alex = "+13852120289";
    let sam = "+13852120290";
    let (_directory, client, config, context) = linked_group(&[alex, sam]);
    let db = sqlcipher(&config.database_path);
    let books: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM contact_books WHERE forgotten=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(books, 0);
    client
        .ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            incoming("national-message", "x"),
            Some(RcsGroupSender::Address(alex.into())),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    let row = RcsProviderRow {
        transaction_id: Some(mirrored_transaction_id("national-message")),
        ..restricted_text_row(309, &["(385) 212-0289", "3852120290"], now_ms() + 180_000)
    };
    assert_eq!(
        client.route_rcs_provider_row(row).unwrap(),
        RcsProviderRowRoute::Alert
    );
}

#[test]
fn mirrored_group_link_and_capture_order_deduplicates() {
    for link_first in [true, false] {
        let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
        client.set_mms_own_address("sim", SELF).unwrap();
        let db = sqlcipher(&config.database_path);
        let other = ConversationId::new();
        db.execute("INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)", rusqlite::params![config.device_id.to_string(), "generation", "sim", "thread", other.to_string()]).unwrap();
        let id = "a".repeat(36);
        let observe = || {
            client
                .ingest_rcs_receive_observation(
                    context.conversation_id,
                    context.ownership_generation,
                    incoming(&id, &char::from(b'x').to_string()),
                    Some(RcsGroupSender::Address(ALEX.into())),
                    RcsObservationProvenance::Live,
                )
                .unwrap()
        };
        if link_first {
            assert_eq!(observe(), RcsReceiveOutcome::Inserted);
        }
        let acquisition = client
            .begin_mms_acquisition(mirrored_group_input("row", &id))
            .unwrap();
        assert_eq!(acquisition.conversation_id, context.conversation_id);
        let captured = client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        assert_eq!(captured.duplicate, link_first);
        if !link_first {
            assert_eq!(observe(), RcsReceiveOutcome::Duplicate);
        }
        assert_eq!(client.messages(context.conversation_id).unwrap().len(), 1);
        assert!(client.messages(other).unwrap().is_empty());
        let total: i64 = db
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, 1);
        let mapped: String = db
            .query_row(
                "SELECT conversation_id FROM mms_thread_conversations",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(mapped, other.to_string());
    }
}

#[test]
fn mirrored_group_different_ids_keep_both_messages() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    client
        .ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            incoming(&"a".repeat(36), &char::from(b'x').to_string()),
            Some(RcsGroupSender::Address(ALEX.into())),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    let acquisition = client
        .begin_mms_acquisition(mirrored_group_input("row", &"b".repeat(36)))
        .unwrap();
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert_eq!(client.messages(context.conversation_id).unwrap().len(), 2);
}

#[test]
fn mirrored_group_without_own_address_keeps_thread_mapping() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let mut carrier = mirrored_group_input("carrier", &"a".repeat(36));
    carrier.transaction_id = None;
    let prior = client.begin_mms_acquisition(carrier).unwrap();
    let acquisition = client
        .begin_mms_acquisition(mirrored_group_input("row", &"a".repeat(36)))
        .unwrap();
    assert_eq!(acquisition.conversation_id, prior.conversation_id);
    assert_ne!(acquisition.conversation_id, context.conversation_id);
}

#[test]
fn non_mirrored_group_rebinds_empty_thread_mapping() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let db = sqlcipher(&config.database_path);
    let orphan = ConversationId::new();
    db.execute("INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)", rusqlite::params![config.device_id.to_string(), "generation", "sim", "thread", orphan.to_string()]).unwrap();
    let mut row = mirrored_group_input("row", &"a".repeat(36));
    row.transaction_id = None;
    let acquisition = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(acquisition.conversation_id, context.conversation_id);
    let mapping: String = db
        .query_row(
            "SELECT conversation_id FROM mms_thread_conversations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mapping, context.conversation_id.to_string());
}

#[test]
fn non_mirrored_group_keeps_thread_mapping() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let mut carrier = mirrored_group_input("carrier", &"a".repeat(36));
    carrier.transaction_id = None;
    carrier.recipients = vec![LEE.into()];
    let prior = client.begin_mms_acquisition(carrier).unwrap();
    assert_ne!(prior.conversation_id, context.conversation_id);
    let mut second = mirrored_group_input("second", &"a".repeat(36));
    second.transaction_id = None;
    let acquisition = client.begin_mms_acquisition(second).unwrap();
    assert_eq!(acquisition.conversation_id, prior.conversation_id);
}

#[test]
fn previously_unavailable_group_row_is_quarantined_on_reoffer() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let original = mirrored_group_input("row", &"a".repeat(36));
    let mut rejected = original.clone();
    rejected.transaction_id = Some("x".repeat(1025));
    let acquisition = client.begin_mms_acquisition(rejected).unwrap();
    assert_eq!(acquisition.state, MmsAcquisitionState::Unavailable);
    let conn = sqlcipher(&config.database_path);
    conn.execute(
        "UPDATE mms_acquisitions SET input=json_set(input, '$.transaction_id', ?), source_instance_id=? WHERE acquisition_id=?",
        rusqlite::params![original.transaction_id, original.transaction_id, acquisition.acquisition_id],
    ).unwrap();
    assert!(matches!(
        client.begin_mms_acquisition_outcome(original).unwrap(),
        MmsBeginOutcome::Quarantined(_)
    ));
    assert!(client.messages(context.conversation_id).unwrap().is_empty());
}

#[test]
fn ambiguous_mirrored_group_rosters_keep_thread_mapping() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    client.set_mms_own_address("sim", SELF).unwrap();
    let mut carrier = mirrored_group_input("carrier", &"a".repeat(36));
    carrier.transaction_id = None;
    carrier.recipients = vec![LEE.into()];
    let prior = client.begin_mms_acquisition(carrier).unwrap();
    let db = sqlcipher(&config.database_path);
    let other = ConversationId::new().to_string();
    let original = context.conversation_id.to_string();
    db.execute(
        "INSERT INTO rcs_group_mapping SELECT ?, 'other-google', gateway_device_id, state, proved_member_revision, member_set_digest, proof_observed_at_ms, snapshot_token, created_at_ms, updated_at_ms FROM rcs_group_mapping WHERE conversation_id=?",
        rusqlite::params![other, original],
    ).unwrap();
    db.execute(
        "INSERT INTO conversation_group_members SELECT ?, canonical_address FROM conversation_group_members WHERE conversation_id=?",
        rusqlite::params![other, original],
    ).unwrap();
    let acquisition = client
        .begin_mms_acquisition(mirrored_group_input("row", &"a".repeat(36)))
        .unwrap();
    assert_eq!(acquisition.conversation_id, prior.conversation_id);
}

#[test]
fn ambiguous_active_roster_does_not_rebind_orphan_to_legacy_fallback() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-group-receive", &vault);
    let client = unlocked(&config, &vault);
    client.set_mms_own_address("sim", SELF).unwrap();
    publish_current_gateway(&client, &config);
    authorize_local_link_gateway(&client, &config);
    let now = now_ms();
    client
        .ingest_group_candidates(&snapshot(1, vec![group(&[ALEX, SAM], now)]), now)
        .unwrap();
    let context = client.rcs_receive_context(GOOGLE).unwrap().unwrap();
    let db = sqlcipher(&config.database_path);
    let other = ConversationId::new().to_string();
    let original = context.conversation_id.to_string();
    db.execute(
        "INSERT INTO rcs_group_mapping SELECT ?, 'other-google', gateway_device_id, state, proved_member_revision, member_set_digest, proof_observed_at_ms, snapshot_token, created_at_ms, updated_at_ms FROM rcs_group_mapping WHERE conversation_id=?",
        rusqlite::params![other, original],
    ).unwrap();
    db.execute(
        "INSERT INTO conversation_group_members SELECT ?, canonical_address FROM conversation_group_members WHERE conversation_id=?",
        rusqlite::params![other, original],
    ).unwrap();
    // A legacy MMS conversation with the same roster, not backed by any RCS group. Acquired only
    // after the roster is ambiguous, so it becomes a distinct unrostered conversation.
    let mut legacy = mirrored_group_input("legacy", &"a".repeat(36));
    legacy.transaction_id = None;
    legacy.source.provider_thread_id = Some("legacy-thread".into());
    let legacy = client.begin_mms_acquisition(legacy).unwrap();
    client
        .complete_mms_acquisition(&legacy.acquisition_id)
        .unwrap();
    assert_ne!(legacy.conversation_id, context.conversation_id);
    assert_ne!(legacy.conversation_id.to_string(), other);
    let member_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM conversation_group_members WHERE conversation_id=?",
            [legacy.conversation_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(member_count, 0);
    let orphan = ConversationId::new();
    db.execute("INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)", rusqlite::params![config.device_id.to_string(), "generation", "sim", "thread", orphan.to_string()]).unwrap();
    let mut carrier = mirrored_group_input("carrier", &"b".repeat(36));
    carrier.transaction_id = None;
    let acquisition = client.begin_mms_acquisition(carrier).unwrap();
    assert_eq!(acquisition.conversation_id, orphan);
    assert_ne!(acquisition.conversation_id, legacy.conversation_id);
}

#[test]
fn mirrored_group_capture_preserves_receivable_mapping_state() {
    for state in ["live", "paused", "proving"] {
        let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
        client.set_mms_own_address("sim", SELF).unwrap();
        let db = sqlcipher(&config.database_path);
        db.execute("UPDATE rcs_group_mapping SET state=?", [state])
            .unwrap();
        let before: String = db.query_row(
            "SELECT json_array(conversation_id, google_conversation_id, gateway_device_id, state, proved_member_revision, member_set_digest, proof_observed_at_ms, snapshot_token, created_at_ms, updated_at_ms) FROM rcs_group_mapping", [], |row| row.get(0)
        ).unwrap();
        let counts = || -> (i64, i64, i64) {
            db.query_row(
                "SELECT (SELECT COUNT(*) FROM conversation_group_members), (SELECT COUNT(*) FROM rcs_group_create_ledger), (SELECT COUNT(*) FROM addresses)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        };
        let counts_before = counts();
        let acquisition = client
            .begin_mms_acquisition(mirrored_group_input("row", &"a".repeat(36)))
            .unwrap();
        assert_eq!(acquisition.conversation_id, context.conversation_id);
        client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        let after: String = db.query_row(
            "SELECT json_array(conversation_id, google_conversation_id, gateway_device_id, state, proved_member_revision, member_set_digest, proof_observed_at_ms, snapshot_token, created_at_ms, updated_at_ms) FROM rcs_group_mapping", [], |row| row.get(0)
        ).unwrap();
        assert_eq!(before, after);
        assert_eq!(counts_before, counts());
    }
}

#[test]
fn outgoing_mirrored_group_echo_order_preserves_existing_risk() {
    for echo_first in [true, false] {
        let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
        client.set_mms_own_address("sim", SELF).unwrap();
        let body = char::from(b'x').to_string();
        let queued = client
            .queue_mms(
                OutgoingMms {
                    conversation_id: context.conversation_id,
                    recipients: vec![ALEX.into(), SAM.into()],
                    body: body.clone(),
                    attachment_ids: Vec::new(),
                    subject: None,
                },
                GatewayRoute::Carrier {
                    gateway_device_id: config.device_id,
                    subscription_id: "sim".into(),
                },
            )
            .unwrap();
        let db = sqlcipher(&config.database_path);
        db.execute(
            "INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms) VALUES(?,?,1,zeroblob(32),?,1)",
            rusqlite::params![queued.command_id.to_string(), "temporary", GOOGLE],
        ).unwrap();
        let mirror = "a".repeat(36);
        let echo = || {
            let mut record = incoming(&mirror, &body);
            record.direction = Direction::Outgoing;
            record.tmp_id = Some("temporary".into());
            client
                .ingest_rcs_receive_observation(
                    context.conversation_id,
                    context.ownership_generation,
                    record,
                    Some(RcsGroupSender::SelfSent),
                    RcsObservationProvenance::Live,
                )
                .unwrap()
        };
        if echo_first {
            assert_eq!(echo(), RcsReceiveOutcome::OutgoingMatched);
        }
        let mut row = mirrored_group_input("row", &mirror);
        row.direction = Direction::Outgoing;
        row.sender_address = Some(SELF.into());
        let acquisition = client.begin_mms_acquisition(row).unwrap();
        client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        if !echo_first {
            assert_eq!(echo(), RcsReceiveOutcome::OutgoingMatched);
        }
        assert_eq!(
            client.messages(context.conversation_id).unwrap().len(),
            if echo_first { 1 } else { 2 }
        );
    }
}

/// A linked group of ALEX and SAM whose newest message is a link row from ALEX.
fn linked_group_after_a_link_message()
-> (tempfile::TempDir, Client, ClientConfig, RcsReceiveContext) {
    let (directory, client, config, context) = linked_group(&[ALEX, SAM]);
    let outcome = client
        .ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            incoming(&"a".repeat(36), "hello"),
            Some(RcsGroupSender::Address(ALEX.into())),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Inserted);
    (directory, client, config, context)
}

fn new_message_to(client: &Client, recipients: &[&str]) -> ComposeDraft {
    client
        .save_new_compose_draft(ComposeDraftUpdate {
            text: "hi".into(),
            recipients: recipients.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        })
        .unwrap()
}

#[test]
fn new_message_to_metadata_only_linked_group_uses_its_roster() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    assert!(client.messages(context.conversation_id).unwrap().is_empty());
    let draft = new_message_to(&client, &[SAM, ALEX]);
    assert_eq!(draft.conversation_id, context.conversation_id);
}

#[test]
fn new_message_to_metadata_only_withdrawn_group_starts_elsewhere() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    assert!(client.messages(context.conversation_id).unwrap().is_empty());
    sqlcipher(&config.database_path)
        .execute("UPDATE rcs_group_mapping SET state='withdrawn'", [])
        .unwrap();
    let draft = new_message_to(&client, &[SAM, ALEX]);
    assert_ne!(draft.conversation_id, context.conversation_id);
}

#[test]
fn new_message_to_the_last_sender_is_not_filed_into_the_group() {
    let (_directory, client, _config, context) = linked_group_after_a_link_message();
    let private = new_message_to(&client, &[ALEX]);
    assert_ne!(private.conversation_id, context.conversation_id);
}

#[test]
fn new_message_to_the_last_sender_ignores_a_stale_draft_in_the_group() {
    let (_directory, client, _config, context) = linked_group_after_a_link_message();
    // An earlier reply left one guessed recipient on the group's own draft.
    let reply = client
        .create_compose_draft(Some(context.conversation_id))
        .unwrap();
    let stale = client
        .save_compose_draft(
            reply.draft_id,
            reply.revision,
            ComposeDraftUpdate {
                recipients: vec![ALEX.into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(stale.conversation_id, context.conversation_id);
    let private = new_message_to(&client, &[ALEX]);
    assert_ne!(private.conversation_id, context.conversation_id);
}

#[test]
fn new_message_to_the_whole_roster_is_filed_into_the_linked_group() {
    let (_directory, client, _config, context) = linked_group_after_a_link_message();
    let group_message = new_message_to(&client, &[SAM, ALEX]);
    assert_eq!(group_message.conversation_id, context.conversation_id);
}

#[test]
fn new_message_to_the_roster_of_a_withdrawn_group_starts_elsewhere() {
    let (_directory, client, config, context) = linked_group_after_a_link_message();
    sqlcipher(&config.database_path)
        .execute("UPDATE rcs_group_mapping SET state='withdrawn'", [])
        .unwrap();
    let after_withdrawal = new_message_to(&client, &[SAM, ALEX]);
    assert_ne!(after_withdrawal.conversation_id, context.conversation_id);
}

#[test]
fn reply_recipients_refuses_a_linked_group_message() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let outcome = client
        .ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            incoming(&"a".repeat(36), "hello"),
            Some(RcsGroupSender::Address(ALEX.into())),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Inserted);
    let message = client
        .messages(context.conversation_id)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(message.payload.sender_address.as_deref(), Some(ALEX));
    assert!(matches!(
        client.reply_recipients(message.payload.record.message_id),
        Err(peppy_client_core::Error::InvalidRequest("group reply"))
    ));
}

#[test]
fn live_group_resolves_a_receive_context_and_joins_history_recovery() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    assert_eq!(context.google_conversation_id, GOOGLE);
    let lanes = client.rcs_link_owned_conversations().unwrap();
    assert!(
        lanes
            .iter()
            .any(|lane| lane.conversation_id == context.conversation_id
                && lane.google_conversation_id == GOOGLE),
        "group lanes are enumerated with the 1:1 lanes for recovery"
    );
    assert_eq!(
        client
            .complete_rcs_recovery(
                context.conversation_id,
                context.ownership_generation,
                now_ms()
            )
            .unwrap(),
        RcsRecoveryOutcome::Recorded,
        "recovery fences on the group lane generation exactly as 1:1"
    );
}

#[test]
fn incoming_group_message_is_attributed_to_its_roster_member_and_dedupes() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let conversation = context.conversation_id;
    let observe = |sender: RcsGroupSender| {
        client
            .ingest_rcs_receive_observation(
                conversation,
                context.ownership_generation,
                incoming("m-1", "hi"),
                Some(sender),
                RcsObservationProvenance::Live,
            )
            .unwrap()
    };
    assert_eq!(
        observe(RcsGroupSender::Address(ALEX.into())),
        RcsReceiveOutcome::Inserted
    );
    assert_eq!(
        only_message(&client, conversation)
            .payload
            .sender_address
            .as_deref(),
        Some(ALEX)
    );
    assert_eq!(
        observe(RcsGroupSender::Address(ALEX.into())),
        RcsReceiveOutcome::Duplicate
    );
    assert!(
        client
            .proved_group_member_revision(conversation)
            .unwrap()
            .is_some(),
        "an attributed message keeps the mapping Live"
    );
}

#[test]
fn unknown_or_unrostered_sender_is_ingested_unattributed_and_pauses_for_reprove() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let conversation = context.conversation_id;
    assert_eq!(
        client
            .ingest_rcs_receive_observation(
                conversation,
                context.ownership_generation,
                incoming("m-unknown", "who?"),
                Some(RcsGroupSender::UnknownMember),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
    assert_eq!(
        only_message(&client, conversation).payload.sender_address,
        None
    );
    assert_eq!(
        client.proved_group_member_revision(conversation).unwrap(),
        None,
        "an unknown sender pauses the mapping"
    );
    assert!(
        client.rcs_receive_context(GOOGLE).unwrap().is_some(),
        "receive never stops for a paused group"
    );

    assert_eq!(
        client
            .ingest_rcs_receive_observation(
                conversation,
                context.ownership_generation,
                incoming("m-lee", "not on the roster"),
                Some(RcsGroupSender::Address(LEE.into())),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
    let senders = client
        .messages(conversation)
        .unwrap()
        .into_iter()
        .map(|message| message.payload.sender_address)
        .collect::<Vec<_>>();
    assert_eq!(
        senders,
        vec![None, None],
        "a sender outside the roster is never attributed to a member"
    );

    client
        .ingest_group_candidates(&snapshot(2, vec![group(&[ALEX, SAM], now_ms())]), now_ms())
        .unwrap();
    assert!(
        client
            .proved_group_member_revision(conversation)
            .unwrap()
            .is_some(),
        "the next snapshot re-proves the paused mapping"
    );
}

#[test]
fn self_sent_group_observation_is_outgoing_and_never_attributed() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let conversation = context.conversation_id;
    let record = RcsProjectedRecord {
        direction: Direction::Outgoing,
        ..incoming("m-mine", "sent from my tablet")
    };
    assert_eq!(
        client
            .ingest_rcs_receive_observation(
                conversation,
                context.ownership_generation,
                record,
                Some(RcsGroupSender::SelfSent),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::UnmatchedOutgoing
    );
    assert_eq!(
        only_message(&client, conversation).payload.sender_address,
        None
    );
}

#[test]
fn withdrawn_group_refuses_receive_and_leaves_recovery() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let report = client
        .ingest_group_candidates(&snapshot(2, vec![]), now_ms())
        .unwrap();
    assert_eq!(report.withdrawn, 1);
    assert!(client.rcs_receive_context(GOOGLE).unwrap().is_none());
    assert!(
        client
            .rcs_link_owned_conversations()
            .unwrap()
            .iter()
            .all(|lane| lane.conversation_id != context.conversation_id)
    );
    assert_eq!(
        client
            .ingest_rcs_receive_observation(
                context.conversation_id,
                context.ownership_generation,
                incoming("m-late", "after withdrawal"),
                Some(RcsGroupSender::Address(ALEX.into())),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven)
    );
}

#[test]
fn group_provider_rows_route_by_exact_roster_and_detect_only_restricted_text() {
    let (_directory, client, _config, context) = linked_group(&[ALEX, SAM]);
    let observed = now_ms();
    let delivered = RcsProjectedRecord {
        alternate_message_ids: vec!["MxGroupMessage".into()],
        ..incoming("m-delivered", "hi")
    };
    client
        .ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            delivered,
            Some(RcsGroupSender::Address(ALEX.into())),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    let delivered_copy = RcsProviderRow {
        transaction_id: Some(mirrored_transaction_id("MxGroupMessage")),
        ..restricted_text_row(301, &[ALEX, SAM], observed)
    };
    assert_eq!(
        client.route_rcs_provider_row(delivered_copy).unwrap(),
        RcsProviderRowRoute::DetectorRecorded,
        "the copy of a message the link delivered to the exact roster is left alone"
    );
    let undelivered_copy = RcsProviderRow {
        transaction_id: Some(mirrored_transaction_id("MxNeverDelivered")),
        ..restricted_text_row(304, &[ALEX, SAM], observed - 60_000)
    };
    assert_eq!(
        client
            .route_rcs_provider_row_result(undelivered_copy)
            .unwrap(),
        RcsProviderRowRouteResult {
            route: RcsProviderRowRoute::Provider,
            reason: Some(RcsProviderRouteReason::LinkLate),
        },
        "an exact roster match alone does not withhold a row"
    );
    assert_eq!(
        client
            .route_rcs_provider_row(restricted_text_row(302, &[ALEX], observed))
            .unwrap(),
        RcsProviderRowRoute::Alert,
        "a partial roster is ambiguous while a link lane exists"
    );
    let unrestricted = RcsProviderRow {
        restricted: false,
        ..restricted_text_row(303, &[ALEX, SAM], observed)
    };
    assert_eq!(
        client.route_rcs_provider_row_result(unrestricted).unwrap(),
        RcsProviderRowRouteResult {
            route: RcsProviderRowRoute::Provider,
            reason: Some(RcsProviderRouteReason::NotRestrictedText),
        }
    );
}

#[test]
fn provider_group_roster_routing_handles_states_ambiguity_and_empty_rosters() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    let observed = now_ms();
    let record = RcsProjectedRecord {
        alternate_message_ids: vec!["MxRosterProbe".into()],
        ..incoming("roster-probe", "probe")
    };
    assert_eq!(
        client
            .ingest_rcs_receive_observation(
                context.conversation_id,
                context.ownership_generation,
                record,
                Some(RcsGroupSender::Address(ALEX.into())),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
    let row = |id, addresses: &[&str]| RcsProviderRow {
        transaction_id: Some(mirrored_transaction_id("MxRosterProbe")),
        ..restricted_text_row(id, addresses, observed)
    };
    let db = sqlcipher(&config.database_path);
    for (id, state) in [(401, "live"), (402, "paused"), (403, "proving")] {
        db.execute("UPDATE rcs_group_mapping SET state=?", [state])
            .unwrap();
        assert_eq!(
            client
                .route_rcs_provider_row(row(id, &[ALEX, SAM]))
                .unwrap(),
            RcsProviderRowRoute::DetectorRecorded,
            "{state}"
        );
        let routed: String = db
            .query_row(
                "SELECT conversation_id FROM rcs_provider_detectors WHERE provider_row_id=?",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(routed, context.conversation_id.to_string());
    }
    assert_eq!(
        client.route_rcs_provider_row(row(404, &[ALEX])).unwrap(),
        RcsProviderRowRoute::Alert
    );
    assert_eq!(
        client
            .route_rcs_provider_row(row(405, &[ALEX, SAM, LEE]))
            .unwrap(),
        RcsProviderRowRoute::Alert
    );

    let other = ConversationId::new().to_string();
    let original = context.conversation_id.to_string();
    db.execute(
        "INSERT INTO rcs_group_mapping SELECT ?, 'other-google', gateway_device_id, state, proved_member_revision, member_set_digest, proof_observed_at_ms, snapshot_token, created_at_ms, updated_at_ms FROM rcs_group_mapping WHERE conversation_id=?",
        rusqlite::params![other, original],
    ).unwrap();
    db.execute(
        "INSERT INTO conversation_group_members SELECT ?, canonical_address FROM conversation_group_members WHERE conversation_id=?",
        rusqlite::params![other, original],
    ).unwrap();
    assert_eq!(
        client
            .route_rcs_provider_row(row(406, &[ALEX, SAM]))
            .unwrap(),
        RcsProviderRowRoute::Alert
    );
    db.execute(
        "DELETE FROM rcs_group_mapping WHERE conversation_id=?",
        [&other],
    )
    .unwrap();
    db.execute(
        "DELETE FROM conversation_group_members WHERE conversation_id=?",
        [&other],
    )
    .unwrap();
    db.execute(
        "UPDATE rcs_group_mapping SET state='withdrawn' WHERE conversation_id=?",
        [&original],
    )
    .unwrap();
    assert_eq!(
        client
            .route_rcs_provider_row(row(407, &[ALEX, SAM]))
            .unwrap(),
        RcsProviderRowRoute::Alert
    );
    db.execute(
        "UPDATE rcs_group_mapping SET state='live' WHERE conversation_id=?",
        [&original],
    )
    .unwrap();
    db.execute(
        "DELETE FROM conversation_group_members WHERE conversation_id=?",
        [&original],
    )
    .unwrap();
    assert_eq!(
        client
            .route_rcs_provider_row(row(408, &[ALEX, SAM]))
            .unwrap(),
        RcsProviderRowRoute::Alert
    );
    assert_eq!(
        client.route_rcs_provider_row(row(409, &[SELF])).unwrap(),
        RcsProviderRowRoute::Alert
    );
}

#[test]
fn group_typing_attributes_only_live_roster_members() {
    let (_directory, client, config, context) = linked_group(&[ALEX, SAM]);
    let conversation = context.conversation_id;
    client
        .enable_live_typing(
            LiveEnableContext {
                trusted_roster: vec![config.device_id],
                local_gateway_device_id: config.device_id,
                local_executor: LiveExecutor::CurrentGateway,
            },
            LiveClock {
                wall_ms: 1_000,
                mono_ms: 1_000,
            },
        )
        .unwrap();
    let seal = |participant: Option<&str>, origin: TypingOriginV2, mono: u64| {
        client
            .seal_typing_signal_v2(
                conversation,
                config.device_id,
                origin,
                participant.map(str::to_owned),
                TypingStateV2::Started,
                LiveClock {
                    wall_ms: mono as i64,
                    mono_ms: mono,
                },
            )
            .unwrap()
    };
    assert!(
        seal(Some(ALEX), TypingOriginV2::GoogleContact, 1_001).is_some(),
        "a roster member of a Live group is attributable"
    );
    assert!(
        seal(Some(LEE), TypingOriginV2::GoogleContact, 5_001).is_none(),
        "a non-member is never sealed"
    );
    assert!(
        seal(None, TypingOriginV2::VaultDevice, 9_001).is_some(),
        "the user's own typing flows while the group is Live"
    );

    client
        .ingest_rcs_receive_observation(
            conversation,
            context.ownership_generation,
            incoming("m-unknown", "?"),
            Some(RcsGroupSender::UnknownMember),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    assert!(
        seal(None, TypingOriginV2::VaultDevice, 13_001).is_none(),
        "outbound typing into a paused group is suppressed"
    );
}

#[test]
fn live_group_typing_flows_between_gateway_and_desktop() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_config = config(&directory, "typing-gateway", &vault);
    let desktop_config = config(&directory, "typing-desktop", &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let desktop = unlocked(&desktop_config, &vault);
    publish_current_gateway(&gateway, &gateway_config);
    authorize_local_link_gateway(&gateway, &gateway_config);
    let now = now_ms();
    gateway
        .ingest_group_candidates(&snapshot(1, vec![group(&[ALEX, SAM], now)]), now)
        .unwrap();
    let context = gateway.rcs_receive_context(GOOGLE).unwrap().unwrap();
    let conversation = context.conversation_id;
    gateway
        .publish_rcs_eligibility_from_lifecycle(&[conversation], now)
        .unwrap();
    let mut server = Server::default();
    server.upload(&gateway);
    server.sync(&desktop);
    assert_eq!(
        desktop
            .rcs_eligibility_projection(conversation, gateway_config.device_id, now)
            .unwrap()
            .unwrap()
            .eligibility,
        RcsEligibility::Eligible
    );
    let clock = |offset: u64| LiveClock {
        wall_ms: now + offset as i64,
        mono_ms: 1_000 + offset,
    };
    let roster = vec![gateway_config.device_id, desktop_config.device_id];
    for (client, executor) in [
        (&gateway, LiveExecutor::CurrentGateway),
        (&desktop, LiveExecutor::None),
    ] {
        client
            .enable_live_typing(
                LiveEnableContext {
                    trusted_roster: roster.clone(),
                    local_gateway_device_id: gateway_config.device_id,
                    local_executor: executor,
                },
                clock(0),
            )
            .unwrap();
    }
    let seal = |client: &Client, origin, participant: Option<&str>, offset| {
        client
            .seal_typing_signal_v2(
                conversation,
                gateway_config.device_id,
                origin,
                participant.map(str::to_owned),
                TypingStateV2::Started,
                clock(offset),
            )
            .unwrap()
            .unwrap()
            .signal
    };
    let first = seal(&gateway, TypingOriginV2::GoogleContact, Some(ALEX), 1);
    let challenge = desktop
        .open_typing_signal_v2(&first, clock(1))
        .unwrap()
        .reply
        .unwrap();
    let ack = gateway
        .open_typing_signal_v2(&challenge, clock(2))
        .unwrap()
        .reply
        .unwrap();
    assert!(
        desktop
            .open_typing_signal_v2(&ack, clock(3))
            .unwrap()
            .session_update
            .is_some()
    );
    let second = seal(&gateway, TypingOriginV2::GoogleContact, Some(ALEX), 3_001);
    assert!(matches!(
        desktop.open_typing_signal_v2(&second, clock(3_001)).unwrap().action,
        Some(LiveAction::Display { participant: Some(member), .. }) if member == ALEX
    ));

    // The gateway's own mapping, not a self-projection, must admit inbound group typing.
    let conn = sqlcipher(&gateway_config.database_path);
    conn.execute_batch(
        "CREATE TEMP TABLE saved_projection AS SELECT * FROM rcs_link_eligibility_projection",
    )
    .unwrap();
    conn.execute(
        "DELETE FROM rcs_link_eligibility_projection WHERE conversation_id=?",
        [conversation.to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE conversation_group_meta SET link_logical_revision=1, link_writer_device_id=?, link_state='live', link_create_state='none' WHERE conversation_id=?",
        [gateway_config.device_id.to_string(), conversation.to_string()],
    )
    .unwrap();
    let first = seal(&desktop, TypingOriginV2::VaultDevice, None, 3_002);
    let challenge = gateway
        .open_typing_signal_v2(&first, clock(3_002))
        .unwrap()
        .reply
        .expect("live group must issue a challenge");
    let ack = desktop
        .open_typing_signal_v2(&challenge, clock(3_003))
        .unwrap()
        .reply
        .unwrap();
    assert!(
        gateway
            .open_typing_signal_v2(&ack, clock(3_004))
            .unwrap()
            .session_update
            .is_some()
    );
    let second = seal(&desktop, TypingOriginV2::VaultDevice, None, 6_002);
    assert!(matches!(
        gateway.open_typing_signal_v2(&second, clock(6_002)).unwrap().action,
        Some(LiveAction::GatewayTypingIntent { conversation_id, .. }) if conversation_id == conversation
    ));
    // Simulate replay of a newer active register from another gateway, while A remains responsive.
    conn.execute(
        "UPDATE conversation_group_meta SET link_logical_revision=99, link_writer_device_id=?, link_state='live', link_create_state='none' WHERE conversation_id=?",
        [desktop_config.device_id.to_string(), conversation.to_string()],
    )
    .unwrap();
    let inbound = seal(&gateway, TypingOriginV2::GoogleContact, Some(ALEX), 9_002);
    assert!(matches!(
        desktop.open_typing_signal_v2(&inbound, clock(9_002)).unwrap().action,
        Some(LiveAction::Display { participant: Some(member), .. }) if member == ALEX
    ));
    let before = gateway.live_typing_counters().unwrap();
    let former_owner_intent = seal(&desktop, TypingOriginV2::VaultDevice, None, 9_003);
    let outcome = gateway
        .open_typing_signal_v2(&former_owner_intent, clock(9_003))
        .unwrap();
    assert!(
        outcome.action.is_none() && outcome.reply.is_none() && outcome.session_update.is_none()
    );
    let after = gateway.live_typing_counters().unwrap();
    for cause in [LiveTypingCause::FrameReceived, LiveTypingCause::NotEligible] {
        let count = |counters: &Vec<(LiveTypingCause, u64)>| {
            counters
                .iter()
                .find(|(key, _)| *key == cause)
                .map_or(0, |(_, count)| *count)
        };
        assert_eq!(count(&after), count(&before) + 1);
    }
    assert!(
        gateway
            .seal_typing_signal_v2(
                conversation,
                desktop_config.device_id,
                TypingOriginV2::VaultDevice,
                None,
                TypingStateV2::Started,
                clock(9_004),
            )
            .unwrap()
            .is_none(),
        "a live mapping must not authorize a different gateway"
    );
    conn.execute_batch(
        "INSERT OR REPLACE INTO rcs_link_eligibility_projection SELECT * FROM saved_projection",
    )
    .unwrap();
    // Restore the local authority so only the paused mapping can reject the next intent.
    conn.execute(
        "UPDATE conversation_group_meta SET link_logical_revision=1, link_writer_device_id=?, link_state='live', link_create_state='none' WHERE conversation_id=?",
        [gateway_config.device_id.to_string(), conversation.to_string()],
    )
    .unwrap();
    gateway
        .ingest_rcs_receive_observation(
            conversation,
            context.ownership_generation,
            incoming("m-unknown-typing", "?"),
            Some(RcsGroupSender::UnknownMember),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    assert_eq!(
        gateway
            .rcs_eligibility_projection(conversation, gateway_config.device_id, now + 12_003)
            .unwrap()
            .unwrap()
            .eligibility,
        RcsEligibility::Eligible,
        "the stale eligible projection must not override the paused mapping"
    );
    let paused = seal(&desktop, TypingOriginV2::VaultDevice, None, 12_003);
    let outcome = gateway
        .open_typing_signal_v2(&paused, clock(12_003))
        .unwrap();
    assert!(
        outcome.action.is_none() && outcome.reply.is_none() && outcome.session_update.is_none()
    );
}

#[test]
fn group_replay_rechecks_a_participant_removed_by_a_real_snapshot() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_config = config(&directory, "departure-gateway", &vault);
    let desktop_config = config(&directory, "departure-desktop", &vault);
    let third_config = config(&directory, "departure-third", &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let desktop = unlocked(&desktop_config, &vault);
    let third = unlocked(&third_config, &vault);
    publish_current_gateway(&gateway, &gateway_config);
    authorize_local_link_gateway(&gateway, &gateway_config);
    let now = now_ms();
    gateway
        .ingest_group_candidates(&snapshot(1, vec![group(&[ALEX, SAM, LEE], now)]), now)
        .unwrap();
    let conversation = gateway
        .rcs_receive_context(GOOGLE)
        .unwrap()
        .unwrap()
        .conversation_id;
    gateway
        .publish_rcs_eligibility_from_lifecycle(&[conversation], now)
        .unwrap();
    let mut server = Server::default();
    server.upload(&gateway);
    server.sync(&desktop);
    server.sync(&third);
    let clock = |offset: u64| LiveClock {
        wall_ms: now + offset as i64,
        mono_ms: 1_000 + offset,
    };
    let roster = vec![
        gateway_config.device_id,
        desktop_config.device_id,
        third_config.device_id,
    ];
    for (client, executor) in [
        (&gateway, LiveExecutor::CurrentGateway),
        (&desktop, LiveExecutor::None),
        (&third, LiveExecutor::None),
    ] {
        client
            .enable_live_typing(
                LiveEnableContext {
                    trusted_roster: roster.clone(),
                    local_gateway_device_id: gateway_config.device_id,
                    local_executor: executor,
                },
                clock(0),
            )
            .unwrap();
    }
    let start = gateway
        .seal_typing_signal_v2(
            conversation,
            gateway_config.device_id,
            TypingOriginV2::GoogleContact,
            Some(ALEX.into()),
            TypingStateV2::Started,
            clock(1),
        )
        .unwrap()
        .unwrap()
        .signal;
    let first_challenge = desktop
        .open_typing_signal_v2(&start, clock(1))
        .unwrap()
        .reply
        .unwrap();
    let later_challenge = third
        .open_typing_signal_v2(&start, clock(1))
        .unwrap()
        .reply
        .unwrap();
    let response = gateway
        .open_typing_signal_v2(&first_challenge, clock(2))
        .unwrap();
    assert!(response.reply.is_some());
    assert_eq!(response.follow_ups.len(), 1);
    desktop
        .open_typing_signal_v2(&response.reply.unwrap(), clock(2))
        .unwrap();
    assert!(
        matches!(desktop.open_typing_signal_v2(&response.follow_ups[0], clock(2)).unwrap().action,
        Some(LiveAction::Display { participant: Some(member), .. }) if member == ALEX)
    );
    gateway
        .ingest_group_candidates(
            &snapshot(2, vec![group(&[SAM, LEE], now + 3_001)]),
            now + 3_001,
        )
        .unwrap();
    assert!(!gateway.group_roster(conversation).unwrap().contains(ALEX));
    let response = gateway
        .open_typing_signal_v2(&later_challenge, clock(3_002))
        .unwrap();
    assert!(response.reply.is_some());
    assert!(response.follow_ups.is_empty());
}
