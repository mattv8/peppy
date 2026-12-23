#[path = "common/mod.rs"]
mod common;

use common::*;
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

type DetectorRow = (String, i64, i64, i64, i64, i64, i64);
type IdentityRow = (String, String, String, i64);
type OwnershipRow = (
    String,
    String,
    i64,
    Option<String>,
    i64,
    i64,
    Option<String>,
);

fn client() -> (tempfile::TempDir, Client, ConversationId, ClientConfig) {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-receive", &vault);
    let client = common::unlocked(&config, &vault);
    publish_current_gateway(&client, &config);
    (directory, client, ConversationId::new(), config)
}

fn publish_current_gateway(client: &Client, config: &ClientConfig) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now_ms,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now_ms),
            },
            &[],
            now_ms,
        )
        .unwrap();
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

/// The stored local recovery record for a conversation, parsed from SQLCipher metadata.
fn recovery_json(config: &ClientConfig, conversation_id: ConversationId) -> serde_json::Value {
    let json: String = sqlcipher(&config.database_path)
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("rcs_recovery:{conversation_id}")],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str(&json).unwrap()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReceiveRows {
    detectors: Vec<DetectorRow>,
    identities: Vec<IdentityRow>,
    ownership: Vec<OwnershipRow>,
    message_count: i64,
    message_ids: Vec<String>,
}

fn receive_rows(connection: &Connection) -> ReceiveRows {
    let detectors = connection
        .prepare("SELECT conversation_id,provider_row_id,provider_thread_id,provider_type,observed_at_ms,observed_generation,resolved FROM rcs_provider_detectors ORDER BY conversation_id,provider_row_id")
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
        .unwrap();
    let identities = connection
        .prepare("SELECT google_message_id,google_conversation_id,conversation_id,ownership_generation FROM rcs_message_identities ORDER BY google_message_id,google_conversation_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let ownership = connection
        .prepare("SELECT conversation_id,owner,ownership_generation,history_token,detector_floor,observed_detector_high_water,alert_code FROM rcs_lane_ownership ORDER BY conversation_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let message_ids: Vec<String> = connection
        .prepare("SELECT id FROM messages ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    ReceiveRows {
        detectors,
        identities,
        ownership,
        message_count: message_ids.len() as i64,
        message_ids,
    }
}

#[test]
fn link_ownership_is_generation_fenced_and_identities_are_replayed() {
    let (_directory, client, conversation_id, _config) = client();
    let ownership = client
        .begin_rcs_link_ownership(conversation_id, 41)
        .unwrap();
    assert_eq!(ownership.owner, RcsReceiveOwner::Link);
    assert_eq!(ownership.ownership_generation, 1);
    assert!(matches!(
        client.record_rcs_link_identity(
            conversation_id,
            ownership.ownership_generation,
            "google-message",
            "google-conversation"
        ),
        Ok(RcsIdentityOutcome::Recorded)
    ));
    assert!(matches!(
        client.record_rcs_link_identity(
            conversation_id,
            ownership.ownership_generation,
            "google-message",
            "google-conversation"
        ),
        Ok(RcsIdentityOutcome::Duplicate)
    ));
    assert!(matches!(
        client.record_rcs_link_identity(
            conversation_id,
            ownership.ownership_generation + 1,
            "stale-message",
            "google-conversation"
        ),
        Ok(RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale))
    ));
}

#[test]
fn unlink_freezes_link_and_marks_ambiguous_detectors_for_alert() {
    let (_directory, client, conversation_id, _config) = client();
    let link = client
        .begin_rcs_link_ownership(conversation_id, 10)
        .unwrap();
    client
        .record_rcs_provider_detector(
            conversation_id,
            link.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 10,
                provider_thread_id: 2,
                provider_type: 132,
                observed_at_ms: 100,
                observed_generation: link.ownership_generation,
            },
        )
        .unwrap();
    assert_eq!(
        client
            .record_rcs_provider_detector(
                conversation_id,
                link.ownership_generation,
                RcsProviderDetector {
                    provider_row_id: 11,
                    provider_thread_id: 2,
                    provider_type: 132,
                    observed_at_ms: 101,
                    observed_generation: link.ownership_generation,
                }
            )
            .unwrap(),
        RcsIdentityOutcome::Recorded
    );

    let cutover = client.begin_rcs_unlink_cutover(conversation_id).unwrap();
    assert_eq!(cutover.owner, RcsReceiveOwner::Provider);
    assert_eq!(cutover.freeze_detector_floor, 11);
    assert!(cutover.ambiguous_detector_alert);
    assert!(matches!(
        client.record_rcs_link_identity(
            conversation_id,
            link.ownership_generation,
            "late-message",
            "google-conversation"
        ),
        Ok(RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale))
    ));
}

#[test]
fn duplicate_link_identity_is_idempotent_and_rejected_writes_change_nothing() {
    let (_directory, client, conversation_id, config) = client();
    let owner = client.begin_rcs_link_ownership(conversation_id, 0).unwrap();
    assert_eq!(
        client
            .record_rcs_link_identity(
                conversation_id,
                owner.ownership_generation,
                "message",
                "conversation",
            )
            .unwrap(),
        RcsIdentityOutcome::Recorded
    );
    assert_eq!(
        client
            .record_rcs_link_identity(
                conversation_id,
                owner.ownership_generation,
                "message",
                "conversation",
            )
            .unwrap(),
        RcsIdentityOutcome::Duplicate
    );
    let before = recovery_json(&config, conversation_id);
    drop(client);
    let reopened = open(&config);
    assert_eq!(
        reopened
            .record_rcs_link_identity(
                conversation_id,
                owner.ownership_generation + 1,
                "message",
                "conversation",
            )
            .unwrap(),
        RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(recovery_json(&config, conversation_id), before);
}

#[test]
fn identity_is_scoped_to_the_google_conversation_and_stale_writes_are_refused() {
    let (_directory, client, first, _config) = client();
    let second = ConversationId::new();
    let first_owner = client.begin_rcs_link_ownership(first, 7).unwrap();
    let second_owner = client.begin_rcs_link_ownership(second, 9).unwrap();
    assert_eq!(
        client
            .record_rcs_link_identity(
                first,
                first_owner.ownership_generation,
                "message",
                "chat-one"
            )
            .unwrap(),
        RcsIdentityOutcome::Recorded
    );
    assert_eq!(
        client
            .record_rcs_link_identity(
                second,
                second_owner.ownership_generation,
                "message",
                "chat-two"
            )
            .unwrap(),
        RcsIdentityOutcome::Recorded
    );
    assert_eq!(
        client
            .record_rcs_link_identity(
                first,
                first_owner.ownership_generation + 1,
                "late",
                "chat-one"
            )
            .unwrap(),
        RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
}

#[test]
fn proof_handover_cutover_and_relink_preserve_generations() {
    let (_directory, client, conversation_id, _config) = client();
    let link = client
        .begin_rcs_link_ownership(conversation_id, 21)
        .unwrap();
    assert_eq!(link.detector_floor, 21);
    let no_alert = client.begin_rcs_unlink_cutover(conversation_id).unwrap();
    assert!(!no_alert.ambiguous_detector_alert);
    assert_eq!(no_alert.freeze_detector_floor, 21);
    let relink = client
        .begin_rcs_link_ownership(conversation_id, 30)
        .unwrap();
    assert_eq!(relink.owner, RcsReceiveOwner::Link);
    assert_eq!(relink.ownership_generation, link.ownership_generation + 2);
    client
        .record_rcs_provider_detector(
            conversation_id,
            relink.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 31,
                provider_thread_id: 4,
                provider_type: 132,
                observed_at_ms: 1,
                observed_generation: relink.ownership_generation.saturating_sub(1),
            },
        )
        .unwrap();
    let alert = client.begin_rcs_unlink_cutover(conversation_id).unwrap();
    assert!(alert.ambiguous_detector_alert);
    assert_eq!(alert.freeze_detector_floor, 31);
}

#[test]
fn detector_records_never_create_messages_or_link_identities() {
    let (_directory, client, conversation_id, config) = client();
    let link = client
        .begin_rcs_link_ownership(conversation_id, 10)
        .unwrap();
    let connection = sqlcipher(&config.database_path);
    let before = receive_rows(&connection);

    assert_eq!(
        client
            .record_rcs_provider_detector(
                conversation_id,
                link.ownership_generation + 1,
                RcsProviderDetector {
                    provider_row_id: 11,
                    provider_thread_id: 2,
                    provider_type: 132,
                    observed_at_ms: 100,
                    observed_generation: link.ownership_generation.saturating_sub(1),
                }
            )
            .unwrap(),
        RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(receive_rows(&connection), before);

    assert_eq!(
        client
            .record_rcs_provider_detector(
                conversation_id,
                link.ownership_generation,
                RcsProviderDetector {
                    provider_row_id: 11,
                    provider_thread_id: 2,
                    provider_type: 132,
                    observed_at_ms: 100,
                    observed_generation: link.ownership_generation.saturating_sub(1),
                }
            )
            .unwrap(),
        RcsIdentityOutcome::Recorded
    );
    let mut expected = before.clone();
    expected
        .detectors
        .push((conversation_id.to_string(), 11, 2, 132, 100, 0, 0));
    expected.ownership[0].5 = 11;
    assert_eq!(receive_rows(&connection), expected);

    client
        .record_rcs_provider_detector(
            conversation_id,
            link.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 12,
                provider_thread_id: 3,
                provider_type: 133,
                observed_at_ms: 101,
                observed_generation: link.ownership_generation,
            },
        )
        .unwrap();
    expected.detectors.push((
        conversation_id.to_string(),
        12,
        3,
        133,
        101,
        link.ownership_generation as i64,
        0,
    ));
    expected.ownership[0].5 = 12;
    assert_eq!(
        receive_rows(&connection),
        expected,
        "detector writes must not alter identities, ownership, or messages"
    );
}

#[test]
fn detector_pruning_keeps_unresolved_ambiguous_window_rows() {
    let (_directory, client, conversation_id, config) = client();
    let link = client.begin_rcs_link_ownership(conversation_id, 0).unwrap();
    for provider_row_id in 0..1_024 {
        client
            .record_rcs_provider_detector(
                conversation_id,
                link.ownership_generation,
                RcsProviderDetector {
                    provider_row_id,
                    provider_thread_id: 2,
                    provider_type: 132,
                    observed_at_ms: provider_row_id,
                    observed_generation: link.ownership_generation,
                },
            )
            .unwrap();
    }
    let connection = sqlcipher(&config.database_path);
    connection
        .execute(
            "UPDATE rcs_provider_detectors SET resolved=1 WHERE conversation_id=? AND provider_row_id=1",
            [conversation_id.to_string()],
        )
        .unwrap();

    client
        .record_rcs_provider_detector(
            conversation_id,
            link.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 1_024,
                provider_thread_id: 2,
                provider_type: 132,
                observed_at_ms: 1_024,
                observed_generation: link.ownership_generation,
            },
        )
        .unwrap();

    let unresolved_oldest: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM rcs_provider_detectors WHERE conversation_id=? AND provider_row_id=0 AND resolved=0",
            [conversation_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let resolved_oldest: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM rcs_provider_detectors WHERE conversation_id=? AND provider_row_id=1",
            [conversation_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(unresolved_oldest, 1);
    assert_eq!(resolved_oldest, 0);
}

#[test]
fn detector_overflow_sets_alert_without_dropping_unresolved_rows() {
    let (_directory, client, conversation_id, config) = client();
    let link = client.begin_rcs_link_ownership(conversation_id, 0).unwrap();
    for provider_row_id in 0..1_024 {
        client
            .record_rcs_provider_detector(
                conversation_id,
                link.ownership_generation,
                RcsProviderDetector {
                    provider_row_id,
                    provider_thread_id: 2,
                    provider_type: 132,
                    observed_at_ms: provider_row_id,
                    observed_generation: link.ownership_generation,
                },
            )
            .unwrap();
    }

    client
        .record_rcs_provider_detector(
            conversation_id,
            link.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 1_024,
                provider_thread_id: 2,
                provider_type: 132,
                observed_at_ms: 1_024,
                observed_generation: link.ownership_generation,
            },
        )
        .unwrap();

    let connection = sqlcipher(&config.database_path);
    let (count, alert_code): (i64, Option<String>) = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM rcs_provider_detectors WHERE conversation_id=?),alert_code FROM rcs_lane_ownership WHERE conversation_id=?",
            [conversation_id.to_string(), conversation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 1_024);
    assert_eq!(alert_code.as_deref(), Some("detector_overflow"));
    let new_row_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM rcs_provider_detectors WHERE conversation_id=? AND provider_row_id=1024",
            [conversation_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(new_row_count, 0);
}

#[test]
fn overflow_cutover_keeps_high_water_and_stronger_alert() {
    let (_directory, client, conversation_id, _config) = client();
    let link = client.begin_rcs_link_ownership(conversation_id, 0).unwrap();
    for provider_row_id in 0..=1_024 {
        client
            .record_rcs_provider_detector(
                conversation_id,
                link.ownership_generation,
                RcsProviderDetector {
                    provider_row_id,
                    provider_thread_id: 2,
                    provider_type: 132,
                    observed_at_ms: provider_row_id,
                    observed_generation: link.ownership_generation,
                },
            )
            .unwrap();
    }
    let cutover = client.begin_rcs_unlink_cutover(conversation_id).unwrap();
    assert!(cutover.freeze_detector_floor >= 1_024);
    assert_eq!(
        client
            .rcs_receive_state(conversation_id)
            .unwrap()
            .unwrap()
            .alert,
        RcsReceiveAlert::DetectorOverflow
    );
}

#[test]
fn cutover_never_moves_the_detector_floor_backwards() {
    let (_directory, client, conversation_id, _config) = client();
    let first = client
        .begin_rcs_link_ownership(conversation_id, 100)
        .unwrap();
    client
        .record_rcs_provider_detector(
            conversation_id,
            first.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 50,
                provider_thread_id: 2,
                provider_type: 132,
                observed_at_ms: 50,
                observed_generation: first.ownership_generation,
            },
        )
        .unwrap();
    client.begin_rcs_unlink_cutover(conversation_id).unwrap();
    let relink = client
        .begin_rcs_link_ownership(conversation_id, 200)
        .unwrap();
    assert_eq!(
        client
            .begin_rcs_unlink_cutover(conversation_id)
            .unwrap()
            .freeze_detector_floor,
        200
    );
    assert!(relink.ownership_generation > first.ownership_generation);
}

#[test]
fn recovery_progress_and_completion_are_generation_fenced() {
    let (_directory, client, conversation_id, config) = client();
    let ownership = client.begin_rcs_link_ownership(conversation_id, 0).unwrap();
    let generation = ownership.ownership_generation;
    let proof = recovery_json(&config, conversation_id)["watermark_ms"]
        .as_i64()
        .unwrap();
    assert_eq!(
        client
            .record_rcs_recovery_progress(conversation_id, generation, 50, "page-one")
            .unwrap(),
        RcsRecoveryOutcome::Recorded
    );
    let progressed = recovery_json(&config, conversation_id);
    assert_eq!(
        progressed,
        serde_json::json!({
            "v": 1,
            "watermark_ms": proof,
            "resume_hint": {"target_ms": 50, "cursor": "page-one"},
            "incomplete": true
        })
    );
    assert_eq!(
        client
            .record_rcs_recovery_progress(conversation_id, generation + 1, 60, "stale")
            .unwrap(),
        RcsRecoveryOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(
        client
            .complete_rcs_recovery(conversation_id, generation + 1, 60)
            .unwrap(),
        RcsRecoveryOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(
        client
            .clear_rcs_recovery_hint(conversation_id, generation + 1)
            .unwrap(),
        RcsRecoveryOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(recovery_json(&config, conversation_id), progressed);
    assert_eq!(
        client
            .record_rcs_recovery_progress(conversation_id, generation, 50, "not canonical")
            .unwrap(),
        RcsRecoveryOutcome::Rejected(RcsReceiveCode::CursorInvalid)
    );
    assert_eq!(recovery_json(&config, conversation_id), progressed);
}

#[test]
fn complete_takes_the_maximum_watermark_and_clears_the_gap() {
    let (_directory, client, conversation_id, config) = client();
    let generation = client
        .begin_rcs_link_ownership(conversation_id, 0)
        .unwrap()
        .ownership_generation;
    let proof = recovery_json(&config, conversation_id)["watermark_ms"]
        .as_i64()
        .unwrap();
    client
        .record_rcs_recovery_progress(conversation_id, generation, proof + 500, "cursor")
        .unwrap();
    assert_eq!(
        client
            .complete_rcs_recovery(conversation_id, generation, proof + 200)
            .unwrap(),
        RcsRecoveryOutcome::Recorded
    );
    assert_eq!(
        recovery_json(&config, conversation_id),
        serde_json::json!({
            "v": 1,
            "watermark_ms": proof + 200,
            "resume_hint": null,
            "incomplete": false
        })
    );
    client
        .complete_rcs_recovery(conversation_id, generation, proof + 100)
        .unwrap();
    assert_eq!(
        recovery_json(&config, conversation_id)["watermark_ms"],
        proof + 200
    );
}

#[test]
fn cleared_hint_keeps_the_gap_open_for_a_later_retry() {
    let (_directory, client, conversation_id, config) = client();
    let generation = client
        .begin_rcs_link_ownership(conversation_id, 0)
        .unwrap()
        .ownership_generation;
    client
        .record_rcs_recovery_progress(conversation_id, generation, 50, "cursor")
        .unwrap();
    assert_eq!(
        client
            .clear_rcs_recovery_hint(conversation_id, generation)
            .unwrap(),
        RcsRecoveryOutcome::Recorded
    );
    let state = recovery_json(&config, conversation_id);
    assert!(state["resume_hint"].is_null(), "{state}");
    assert_eq!(state["incomplete"], true, "{state}");
}

#[test]
fn recovery_writes_never_enqueue_replication_or_touch_conversation_metadata() {
    let (_directory, client, conversation_id, config) = client();
    let generation = client
        .begin_rcs_link_ownership(conversation_id, 0)
        .unwrap()
        .ownership_generation;
    let connection = sqlcipher(&config.database_path);
    let outbox_before: i64 = connection
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    let metadata_before = client.rcs_conversation_metadata(conversation_id).unwrap();
    client
        .record_rcs_recovery_progress(conversation_id, generation, 50, "cursor")
        .unwrap();
    client
        .complete_rcs_recovery(conversation_id, generation, 50)
        .unwrap();
    client
        .clear_rcs_recovery_hint(conversation_id, generation)
        .unwrap();
    let outbox_after: i64 = connection
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    assert_eq!(outbox_after, outbox_before);
    assert_eq!(
        client.rcs_conversation_metadata(conversation_id).unwrap(),
        metadata_before
    );
}

#[test]
fn receive_state_survives_reopen() {
    let (directory, client, conversation_id, config) = client();
    let ownership = client.begin_rcs_link_ownership(conversation_id, 7).unwrap();
    client
        .record_rcs_provider_detector(
            conversation_id,
            ownership.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 8,
                provider_thread_id: 2,
                provider_type: 132,
                observed_at_ms: 8,
                observed_generation: ownership.ownership_generation,
            },
        )
        .unwrap();
    drop(client);
    let reopened = open(&config);
    let state = reopened
        .rcs_receive_state(conversation_id)
        .unwrap()
        .unwrap();
    assert_eq!(state.owner, RcsReceiveOwner::Link);
    assert_eq!(state.ownership_generation, ownership.ownership_generation);
    assert_eq!(
        (
            state.detector_floor,
            state.observed_detector_high_water,
            state.alert
        ),
        (7, 8, RcsReceiveAlert::None)
    );
    drop(directory);
}

#[test]
fn terminal_unlink_candidates_require_completion_and_are_stably_bounded() {
    let (_directory, client, first, _config) = client();
    client.begin_rcs_link_ownership(first, 1).unwrap();
    for _ in 0..100 {
        client
            .begin_rcs_link_ownership(ConversationId::new(), 1)
            .unwrap();
    }
    assert!(client.rcs_owner_unlink_cutover_candidates().is_err());
    client
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_000,
            1_000,
        )
        .unwrap();
    assert!(client.rcs_owner_unlink_cutover_candidates().is_err());
    client
        .record_rcs_explicit_unlink_completed(1_000, 1_000)
        .unwrap();
    let candidates = client.rcs_owner_unlink_cutover_candidates().unwrap();
    assert_eq!(candidates.len(), 100);
    assert!(
        candidates
            .windows(2)
            .all(|rows| rows[0].conversation_id < rows[1].conversation_id)
    );
    assert!(candidates.iter().all(|row| row.lifecycle_generation == 1));
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 2_000, 2_000)
        .unwrap();
    assert!(client.rcs_owner_unlink_cutover_candidates().is_err());
}

#[test]
fn link_owned_context_enumeration_recovers_every_mapped_lane() {
    let (_directory, client, first, config) = client();
    let connection = sqlcipher(&config.database_path);
    authorize_local_link_gateway(&client, &connection);
    let mut expected = vec![first];
    let mut participants = std::collections::BTreeSet::new();
    client.begin_rcs_link_ownership(first, 1).unwrap();
    assert!(participants.insert("+14155551000".to_owned()));
    insert_route_proof(&connection, first, "google-first", "+14155551000");
    connection
        .execute(
            "INSERT INTO metadata(k,v) VALUES(?,?)",
            rusqlite::params![format!("rcs_link_owner_google:{first}"), "google-first"],
        )
        .unwrap();
    for index in 0..100 {
        let conversation_id = ConversationId::new();
        let participant = format!("+1415555{index:04}");
        expected.push(conversation_id);
        assert!(participants.insert(participant.clone()));
        client.begin_rcs_link_ownership(conversation_id, 1).unwrap();
        insert_route_proof(
            &connection,
            conversation_id,
            &format!("google-{index}"),
            &participant,
        );
        connection
            .execute(
                "INSERT INTO metadata(k,v) VALUES(?,?)",
                rusqlite::params![
                    format!("rcs_link_owner_google:{conversation_id}"),
                    format!("google-{index}"),
                ],
            )
            .unwrap();
    }
    assert_eq!(participants.len(), 101);
    let contexts = client.rcs_link_owned_conversations().unwrap();
    let recovered = contexts
        .iter()
        .map(|context| context.conversation_id.to_string())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(contexts.len(), 101);
    assert_eq!(
        recovered,
        expected
            .into_iter()
            .map(|conversation_id| conversation_id.to_string())
            .collect::<std::collections::BTreeSet<_>>()
    );
    assert!(
        contexts
            .iter()
            .all(|context| context.owner == RcsReceiveOwner::Link)
    );
}

fn authorize_local_link_gateway(client: &Client, connection: &Connection) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now_ms, now_ms)
        .unwrap();
    connection
        .execute(
            "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            [serde_json::json!({
                "link_generation": 1,
                "session_generation": 1,
                "context_revision": 1,
                "link_state": 0,
            })
            .to_string()],
        )
        .unwrap();
}

fn insert_route_proof(
    connection: &Connection,
    conversation_id: ConversationId,
    google_id: &str,
    participant: &str,
) {
    connection
        .execute(
            "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms) VALUES(?, ?, 'one_to_one', 2, ?, 1, 1000)",
            rusqlite::params![conversation_id.to_string(), google_id, vec![0_u8; 32]],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO rcs_mapping_proofs(peppy_conversation_id,mapping_revision,canonical_participant,identity_region,own_identity) VALUES(?,1,?,'US','+14155550100')",
            rusqlite::params![conversation_id.to_string(), participant],
        )
        .unwrap();
    // The proof stands for one whose thread passed the one-to-one guard.
    connection
        .execute(
            "INSERT INTO metadata(k,v) VALUES(?,'1')",
            [format!("rcs_receive_guarded:{conversation_id}")],
        )
        .unwrap();
}

#[test]
fn provider_row_routing_uses_exact_proofs_without_creating_domain_rows() {
    let (_directory, client, link_conversation, config) = client();
    client
        .begin_rcs_link_ownership(link_conversation, 1)
        .unwrap();
    let connection = sqlcipher(&config.database_path);
    insert_route_proof(
        &connection,
        link_conversation,
        "google-link",
        "+14155552671",
    );
    let before_messages: i64 = connection
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    let before_domain_rows: i64 = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM addresses) + (SELECT COUNT(*) FROM sms_acquisitions) + (SELECT COUNT(*) FROM mms_acquisitions)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let route = client
        .route_rcs_provider_row(RcsProviderRow {
            provider_row_id: 9,
            provider_thread_id: 3,
            provider_type: 1,
            observed_at_ms: 1_000,
            transaction_id: None,
            addresses: vec!["+1 (415) 555-2671".into()],
            restricted: true,
            text_only: true,
        })
        .unwrap();
    assert_eq!(route, RcsProviderRowRoute::Provider);
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        before_messages
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM addresses) + (SELECT COUNT(*) FROM sms_acquisitions) + (SELECT COUNT(*) FROM mms_acquisitions)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        before_domain_rows
    );
    client.begin_rcs_unlink_cutover(link_conversation).unwrap();
    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 10,
                provider_thread_id: 4,
                provider_type: 1,
                observed_at_ms: 1_001,
                transaction_id: None,
                addresses: vec!["+14155552671".into()],
                restricted: true,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Provider
    );
    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 12,
                provider_thread_id: 6,
                provider_type: 1,
                observed_at_ms: 1_001,
                transaction_id: None,
                addresses: vec!["+14155559999".into()],
                restricted: true,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Provider
    );
    let second = ConversationId::new();
    insert_route_proof(&connection, second, "google-ambiguous", "+14155552671");
    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 11,
                provider_thread_id: 5,
                provider_type: 1,
                observed_at_ms: 1_002,
                transaction_id: None,
                addresses: vec!["+14155552671".into()],
                restricted: true,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Alert
    );
}

#[test]
fn provider_row_routing_refuses_a_foreign_current_gateway() {
    let (_directory, client, _conversation, config) = client();
    let connection = sqlcipher(&config.database_path);
    connection
        .execute(
            "UPDATE rcs_link_status_projection SET gateway_device_id=?",
            [DeviceId::new().to_string()],
        )
        .unwrap();
    assert!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 1,
                provider_thread_id: 1,
                provider_type: 1,
                observed_at_ms: 1_000,
                transaction_id: None,
                addresses: vec!["+14155552671".into()],
                restricted: true,
                text_only: true,
            })
            .is_err()
    );
}

#[test]
fn unrestricted_provider_row_returns_provider_without_reading_mapping_state() {
    let (_directory, client, _conversation, config) = client();
    let connection = sqlcipher(&config.database_path);
    connection
        .execute(
            "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms) VALUES('not-a-conversation','google','one_to_one',2,?,1,1000)",
            [vec![0_u8; 32]],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO rcs_mapping_proofs(peppy_conversation_id,mapping_revision,canonical_participant,identity_region,own_identity) VALUES('not-a-conversation',1,'+14155552671','US','+14155550100')",
            [],
        )
        .unwrap();

    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 1,
                provider_thread_id: 1,
                provider_type: 1,
                observed_at_ms: 1_000,
                transaction_id: None,
                addresses: vec!["+14155552671".into()],
                restricted: false,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Provider
    );
}

#[test]
fn restricted_text_row_before_proof_time_returns_provider() {
    let (_directory, client, _unused, config) = client();
    let captured = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: "existing".into(),
            provider_message_id: Some("provider-existing".into()),
            imported: true,
        })
        .unwrap();
    client
        .begin_rcs_link_ownership(captured.conversation_id, 1)
        .unwrap();
    let connection = sqlcipher(&config.database_path);
    insert_route_proof(
        &connection,
        captured.conversation_id,
        "google-raw",
        "raw:peer-local",
    );
    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 101,
                provider_thread_id: 17,
                provider_type: 1,
                observed_at_ms: 1_000,
                transaction_id: None,
                addresses: vec!["peer-local".into()],
                restricted: true,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Provider
    );
}

#[test]
fn restricted_text_row_without_mapping_returns_provider() {
    let (_directory, client, _unused, _config) = client();
    let captured = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "unmapped-peer".into(),
            body: "existing".into(),
            provider_message_id: Some("provider-unmapped".into()),
            imported: true,
        })
        .unwrap();
    client
        .begin_rcs_link_ownership(captured.conversation_id, 1)
        .unwrap();
    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 102,
                provider_thread_id: 18,
                provider_type: 1,
                observed_at_ms: 1_000,
                transaction_id: None,
                addresses: vec!["unmapped-peer".into()],
                restricted: true,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Provider
    );
}

#[test]
fn outage_provider_routing_preserves_detector_floor_for_local_link_lane() {
    let (_directory, client, _unused, config) = client();
    let captured = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "outage-peer".into(),
            body: "existing".into(),
            provider_message_id: Some("provider-outage-existing".into()),
            imported: true,
        })
        .unwrap();
    let owner = client
        .begin_rcs_link_ownership(captured.conversation_id, 0)
        .unwrap();
    let states = [
        (RcsCapabilityState::SignedOut, true, true),
        (RcsCapabilityState::NeedsRelink, true, true),
        (RcsCapabilityState::Unlinked, true, true),
        (RcsCapabilityState::Unavailable, false, false),
        (RcsCapabilityState::Linked, false, true),
    ];
    for (index, (state, availability, health)) in states.into_iter().enumerate() {
        let observed_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: config.device_id,
                    state,
                    availability,
                    health,
                    phone_responsive: health,
                    observed_at_ms,
                    capability_revision: u64::try_from(index + 2).unwrap(),
                    feature_bits: 0,
                    linked_since_ms: None,
                },
                &[],
                observed_at_ms,
            )
            .unwrap();
        assert_eq!(
            client
                .route_rcs_provider_row(RcsProviderRow {
                    provider_row_id: i64::try_from(index + 1).unwrap(),
                    provider_thread_id: 20,
                    provider_type: 1,
                    observed_at_ms,
                    transaction_id: None,
                    addresses: vec!["outage-peer".into()],
                    restricted: true,
                    text_only: true,
                })
                .unwrap(),
            RcsProviderRowRoute::Provider
        );
    }
    assert_eq!(owner.owner, RcsReceiveOwner::Link);
    let cutover = client
        .begin_rcs_unlink_cutover(captured.conversation_id)
        .unwrap();
    assert_eq!(cutover.freeze_detector_floor, 0);
    assert!(!cutover.ambiguous_detector_alert);
}

#[test]
fn group_provider_row_never_routes_into_a_single_participant_link_lane() {
    let (_directory, client, _unused, config) = client();
    let captured = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "group-peer-a".into(),
            body: "existing".into(),
            provider_message_id: Some("provider-group-existing".into()),
            imported: true,
        })
        .unwrap();
    client
        .begin_rcs_link_ownership(captured.conversation_id, 0)
        .unwrap();
    let connection = sqlcipher(&config.database_path);
    let before = receive_rows(&connection);
    assert_eq!(
        client
            .route_rcs_provider_row(RcsProviderRow {
                provider_row_id: 201,
                provider_thread_id: 21,
                provider_type: 2,
                observed_at_ms: 1_000,
                transaction_id: None,
                addresses: vec!["group-peer-a".into(), "group-peer-b".into()],
                restricted: true,
                text_only: true,
            })
            .unwrap(),
        RcsProviderRowRoute::Alert
    );
    assert_eq!(receive_rows(&connection), before);
}

const CLAIM_GOOGLE_ID: &str = "google-conversation";
const CLAIM_PARTICIPANT: &str = "raw-peer";

fn claim_observation(participant: &str, revision: u64) -> RcsMappingObservation {
    RcsMappingObservation {
        google_conversation_id: CLAIM_GOOGLE_ID.into(),
        google_candidate_count: 1,
        participants: vec![RcsParticipantObservation {
            identity: participant.into(),
            google_participant_id: "google-peer".into(),
            identifier_type: 1,
            is_visible: true,
            is_me: false,
        }],
        conversation_type: RcsConversationType::Rcs,
        status: "eligible".into(),
        send_mode: RcsSendMode::Automatic,
        read_only: false,
        default_outgoing: true,
        selected_sim_id: "android-subscription-7".into(),
        selected_sim_own_identity: "+12025550100".into(),
        carrier_binding: NativeCarrierRouteBinding {
            carrier_route_id: "android-subscription-7".into(),
            android_subscription_id: 7,
            is_current_default_sms: true,
            own_number_raw: "+12025550100".into(),
            own_number_source: NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
            route_observed_at_ms: 1_000,
            route_context_revision: 1,
            same_handset_evidence_id: "verified-handset".into(),
        },
        outgoing: NativeRcsOutgoing {
            outgoing_id: "google-outgoing".into(),
            sim_participant_id: "google-outgoing".into(),
            own_identity_raw: "+12025550100".into(),
            sim_payload: NativeRcsSimPayload {
                two: 2,
                sim_number: 7,
            },
            rcs_chats_enabled: true,
        },
        native_evidence: NativeRcsEvidence {
            lifetime: NativeRcsLifetime {
                runtime_id: "runtime".into(),
                run_generation: 1,
                link_generation: 4,
                session_generation: 7,
                context_revision: 1,
            },
            lookup_id: "lookup".into(),
            lookup_complete: true,
            google_candidate_count: 1,
            settings_revision: 1,
            settings_provenance: NativeSettingsProvenance::CurrentEvent,
            settings_observed_at_ms: 1_000,
            settings_stream_epoch: 1,
            settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
            current_settings_sims: vec![NativeRcsOutgoing {
                outgoing_id: "google-outgoing".into(),
                sim_participant_id: "google-outgoing".into(),
                own_identity_raw: "+12025550100".into(),
                sim_payload: NativeRcsSimPayload {
                    two: 2,
                    sim_number: 7,
                },
                rcs_chats_enabled: true,
            }],
            settings_validated_at_ms: 1_000,
            conversation_observed_at_ms: 1_000,
        },
        identity_region: "ZZ".into(),
        observed_at_ms: 1_000,
        link_generation: 4,
        session_generation: 7,
        context_revision: 1,
        canonicalizer_revision: 1,
        mapping_revision: revision,
        link_state: RcsLinkState::Linked,
    }
}

fn claim_request(conversation_id: ConversationId) -> RcsLinkOwnershipClaim {
    RcsLinkOwnershipClaim {
        conversation_id,
        google_conversation_id: CLAIM_GOOGLE_ID.into(),
        mapping_revision: 1,
        provider_floor: 3,
        expected_lifecycle_generation: 1,
        expected_link_generation: 4,
        expected_session_generation: 7,
        expected_context_revision: 1,
    }
}

fn claim_client() -> (tempfile::TempDir, Client, ConversationId, ClientConfig) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-claim", &vault);
    let client = open(&config);
    let conversation = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: CLAIM_PARTICIPANT.into(),
            body: String::new(),
            provider_message_id: Some("claim-provider".into()),
            imported: true,
        })
        .unwrap()
        .conversation_id;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    (directory, client, conversation, config)
}

fn verify_claim_mapping(client: &Client, conversation_id: ConversationId, revision: u64) {
    client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation_id),
            sender_address: CLAIM_PARTICIPANT.into(),
            body: String::new(),
            provider_message_id: Some(format!("claim-provider-{revision}")),
            imported: true,
        })
        .unwrap();
    let outcome = client
        .verify_rcs_mapping(&claim_observation(CLAIM_PARTICIPANT, revision), 1_000)
        .unwrap();
    assert!(
        matches!(outcome, RcsMappingOutcome::Mapped(_)),
        "{outcome:?}"
    );
}

#[test]
fn claim_refuses_missing_stale_mismatched_unlinked_and_stale_generations() {
    let (_directory, client, conversation, _config) = claim_client();
    assert_eq!(
        client
            .claim_rcs_link_ownership(claim_request(conversation))
            .unwrap(),
        RcsLinkOwnershipClaimOutcome::Refused
    );
    verify_claim_mapping(&client, conversation, 1);
    for refused in [
        {
            let mut v = claim_request(conversation);
            v.mapping_revision = 2;
            v
        },
        {
            let mut v = claim_request(conversation);
            v.google_conversation_id = "other".into();
            v
        },
        {
            let mut v = claim_request(conversation);
            v.expected_lifecycle_generation += 1;
            v
        },
        {
            let mut v = claim_request(conversation);
            v.expected_link_generation += 1;
            v
        },
        {
            let mut v = claim_request(conversation);
            v.expected_session_generation += 1;
            v
        },
        {
            let mut v = claim_request(conversation);
            v.expected_context_revision += 1;
            v
        },
    ] {
        assert_eq!(
            client.claim_rcs_link_ownership(refused).unwrap(),
            RcsLinkOwnershipClaimOutcome::Refused
        );
    }
}

#[test]
fn claim_owns_publishes_and_reclaims_without_resetting_watermark() {
    let (_directory, client, conversation, config) = claim_client();
    verify_claim_mapping(&client, conversation, 1);
    let claimed = match client
        .claim_rcs_link_ownership(claim_request(conversation))
        .unwrap()
    {
        RcsLinkOwnershipClaimOutcome::Claimed(value) => value,
        RcsLinkOwnershipClaimOutcome::Refused => panic!("claim refused"),
    };
    assert_eq!(claimed.owner, RcsReceiveOwner::Link);
    assert_eq!(
        recovery_json(&config, conversation),
        serde_json::json!({
            "v": 1,
            "watermark_ms": claimed.proof_time_ms,
            "resume_hint": null,
            "incomplete": false
        })
    );
    assert_eq!(
        client.rcs_link_owned_conversations().unwrap()[0].conversation_id,
        conversation
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    client
        .publish_rcs_eligibility_from_lifecycle(&[conversation], now)
        .unwrap();
    assert!(
        client
            .rcs_eligibility_projection(conversation, config.device_id, now)
            .unwrap()
            .is_some()
    );
    verify_claim_mapping(&client, conversation, 2);
    let mut re_claim = claim_request(conversation);
    re_claim.mapping_revision = 2;
    let re_claimed = match client.claim_rcs_link_ownership(re_claim).unwrap() {
        RcsLinkOwnershipClaimOutcome::Claimed(value) => value,
        RcsLinkOwnershipClaimOutcome::Refused => panic!("reclaim refused"),
    };
    assert_eq!(re_claimed.proof_time_ms, claimed.proof_time_ms);
    assert_eq!(
        recovery_json(&config, conversation)["watermark_ms"],
        claimed.proof_time_ms
    );
}

#[test]
fn claim_initial_floor_and_router_guard_band() {
    let (_directory, client, conversation, _config) = claim_client();
    verify_claim_mapping(&client, conversation, 1);
    let before = now_ms();
    let ownership = match client
        .claim_rcs_link_ownership(claim_request(conversation))
        .unwrap()
    {
        RcsLinkOwnershipClaimOutcome::Claimed(value) => value,
        RcsLinkOwnershipClaimOutcome::Refused => panic!("claim refused"),
    };
    let after = now_ms();
    assert!(
        (before - 15 * 60 * 1_000..=after - 15 * 60 * 1_000).contains(&ownership.proof_time_ms)
    );
    for (offset, restricted, text_only, expected, reason) in [
        (
            121_000,
            true,
            true,
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::Unidentified),
        ),
        (
            60_000,
            true,
            true,
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::GuardBand),
        ),
        (
            121_000,
            true,
            false,
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::Media),
        ),
        (
            60_000,
            true,
            false,
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::GuardBand),
        ),
        (
            121_000,
            false,
            false,
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::NotRestrictedText),
        ),
        (
            121_000,
            false,
            true,
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::NotRestrictedText),
        ),
    ] {
        let routed = client
            .route_rcs_provider_row_result(RcsProviderRow {
                provider_row_id: offset,
                provider_thread_id: 1,
                provider_type: 1,
                observed_at_ms: ownership.proof_time_ms + offset,
                transaction_id: None,
                addresses: vec![CLAIM_PARTICIPANT.into()],
                restricted,
                text_only,
            })
            .unwrap();
        assert_eq!(routed.route, expected);
        assert_eq!(routed.reason, reason);
    }
    let pre_proof = client
        .route_rcs_provider_row_result(RcsProviderRow {
            provider_row_id: 122_000,
            provider_thread_id: 1,
            provider_type: 1,
            observed_at_ms: ownership.proof_time_ms,
            transaction_id: None,
            addresses: vec![CLAIM_PARTICIPANT.into()],
            restricted: true,
            text_only: true,
        })
        .unwrap();
    assert_eq!(pre_proof.route, RcsProviderRowRoute::Provider);
    assert_eq!(pre_proof.reason, Some(RcsProviderRouteReason::PreProof));
}

const CLAIM_GOOGLE_ID_TWO: &str = "google-conversation-two";
const THIRD_PARTY: &str = "raw-third-party";

fn capture_from(client: &Client, conversation_id: ConversationId, sender: &str, row: &str) {
    client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation_id),
            sender_address: sender.into(),
            body: String::new(),
            provider_message_id: Some(row.into()),
            imported: true,
        })
        .unwrap();
}

/// A linked gateway holding the participant's thread, plus what another device needs to queue a
/// text through it.
struct SendProofGateway {
    directory: tempfile::TempDir,
    vault: Vault,
    config: ClientConfig,
    client: Client,
    conversation: ConversationId,
    server: Server,
}

fn send_proof_gateway() -> SendProofGateway {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-send-proof", &vault);
    let client = common::unlocked(&config, &vault);
    publish_current_gateway(&client, &config);
    let conversation = ConversationId::new();
    capture_from(&client, conversation, CLAIM_PARTICIPANT, "participant-row");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    SendProofGateway {
        directory,
        vault,
        config,
        client,
        conversation,
        server: Server::default(),
    }
}

impl SendProofGateway {
    /// Proves the chat for a text another device queued to the participant in this thread.
    fn prove_by_send(&mut self, sender_name: &str, revision: u64) -> CommandId {
        let sender = common::unlocked(
            &config(&self.directory, sender_name, &self.vault),
            &self.vault,
        );
        let queued = sender
            .queue_send(
                OutgoingSms {
                    conversation_id: self.conversation,
                    recipients: vec![CLAIM_PARTICIPANT.into()],
                    body: "hello".into(),
                },
                GatewayRoute::RcsLink {
                    gateway_device_id: self.config.device_id,
                },
            )
            .unwrap();
        self.server.upload(&sender);
        self.server.sync(&self.client);
        let outcome = self
            .client
            .verify_rcs_send_mapping(
                &claim_observation(CLAIM_PARTICIPANT, revision),
                queued.command_id,
                1_000,
            )
            .unwrap();
        assert!(
            matches!(outcome, RcsMappingOutcome::Mapped(_)),
            "{outcome:?}"
        );
        queued.command_id
    }

    fn claim(&self, revision: u64) -> RcsLinkOwnershipClaimOutcome {
        let lifecycle = self
            .client
            .rcs_link_lifecycle_generation()
            .unwrap()
            .unwrap();
        self.client
            .claim_rcs_link_ownership(RcsLinkOwnershipClaim {
                mapping_revision: revision,
                expected_lifecycle_generation: lifecycle,
                ..claim_request(self.conversation)
            })
            .unwrap()
    }

    fn owned_lanes(&self) -> usize {
        self.client.rcs_link_owned_conversations().unwrap().len()
    }
}

#[test]
fn a_send_proof_on_the_participants_own_thread_opens_the_receive_lane() {
    let mut gateway = send_proof_gateway();
    gateway.prove_by_send("sender-a", 1);

    assert!(matches!(
        gateway.claim(1),
        RcsLinkOwnershipClaimOutcome::Claimed(_)
    ));
    assert_eq!(gateway.owned_lanes(), 1);
}

/// A send needs only its own recipient, so it may prove a chat on a thread that also carries
/// someone else. That proof must not let the link receive into the thread.
#[test]
fn a_send_proof_on_a_thread_with_another_party_cannot_claim_the_receive_lane() {
    let mut gateway = send_proof_gateway();
    capture_from(
        &gateway.client,
        gateway.conversation,
        THIRD_PARTY,
        "third-party-row",
    );
    gateway.prove_by_send("sender-a", 1);

    assert_eq!(gateway.claim(1), RcsLinkOwnershipClaimOutcome::Refused);
    assert_eq!(gateway.owned_lanes(), 0);
}

const OWN_NUMBER: &str = "+12025550100";
const MIRRORED_MESSAGE_ID: &str = "MxAbCdEfGhIjKlMnOpQr=StU";

fn wall_clock_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// The copy of a chat message with the participant, as the phone's message store holds it.
fn mirrored_row(transaction_id: Option<String>, observed_at_ms: i64) -> RcsProviderRow {
    RcsProviderRow {
        provider_row_id: 77,
        provider_thread_id: 5,
        provider_type: 1,
        observed_at_ms,
        transaction_id,
        addresses: vec![CLAIM_PARTICIPANT.into(), OWN_NUMBER.into()],
        restricted: true,
        text_only: true,
    }
}

fn mirrored_acquisition(provider_message_id: &str) -> MmsAcquisitionInput {
    MmsAcquisitionInput {
        source: MmsSource {
            source_generation: "phone-install-a".into(),
            subscription_id: "android-subscription-7".into(),
            provider_message_id: provider_message_id.into(),
            provider_thread_id: Some("thread-mirror".into()),
        },
        direction: Direction::Incoming,
        sender_address: Some(CLAIM_PARTICIPANT.into()),
        recipients: vec![OWN_NUMBER.into()],
        subject: None,
        body: "mirrored chat message".into(),
        imported: false,
        observed_at_ms: wall_clock_ms(),
        provider_read: None,
        transaction_id: Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
    }
}

/// The link's record of the chat message whose copy carries `MIRRORED_MESSAGE_ID`.
fn link_record() -> RcsProjectedRecord {
    RcsProjectedRecord {
        alternate_message_ids: vec![MIRRORED_MESSAGE_ID.into()],
        ..historical_record("link-message", wall_clock_ms())
    }
}

/// A gateway whose link owns the participant's chat, with that chat's ownership generation.
fn link_owned_gateway() -> (SendProofGateway, u64) {
    let (gateway, generation, _sent) = link_owned_gateway_with_its_send();
    (gateway, generation)
}

/// As `link_owned_gateway`, plus the text another device queued to prove the chat.
fn link_owned_gateway_with_its_send() -> (SendProofGateway, u64, CommandId) {
    let mut gateway = send_proof_gateway();
    gateway
        .client
        .set_mms_own_address("android-subscription-7", OWN_NUMBER)
        .unwrap();
    // A text captured from the phone's store ties that store's thread to the conversation, as
    // it does on a phone: the thread's later rows, mirrored ones included, land in it.
    let text = gateway
        .client
        .begin_sms_acquisition(SmsAcquisitionInput {
            source: SmsSource {
                source_generation: "phone-install-a".into(),
                subscription_id: "android-subscription-7".into(),
                provider_message_id: "thread-text".into(),
                provider_thread_id: Some("thread-mirror".into()),
                broadcast_id: None,
            },
            direction: Direction::Incoming,
            sender_address: Some(CLAIM_PARTICIPANT.into()),
            recipients: Vec::new(),
            body: "text".into(),
            imported: true,
            sent_at_ms: Some(1),
            date_sent_ms: Some(1),
            creator: None,
            provider_read: None,
            source_row_fingerprint: "thread-text-fingerprint".into(),
        })
        .unwrap();
    assert_eq!(text.conversation_id, gateway.conversation);
    let sent = gateway.prove_by_send("sender-a", 1);
    let RcsLinkOwnershipClaimOutcome::Claimed(ownership) = gateway.claim(1) else {
        panic!("the participant's own thread opens a lane");
    };
    (gateway, ownership.ownership_generation, sent)
}

fn fix_routing_proof_time(gateway: &SendProofGateway) {
    assert_eq!(
        sqlcipher(&gateway.config.database_path)
            .execute("UPDATE rcs_lane_ownership SET proof_time_ms=1000000", [])
            .unwrap(),
        1
    );
}

fn message_count(gateway: &SendProofGateway) -> usize {
    gateway.client.messages(gateway.conversation).unwrap().len()
}

#[test]
fn group_mms_with_own_number_suffix_collision_is_not_discarded_as_one_to_one_mirror() {
    for thread in ["thread-group", "thread-unmapped", "thread-mirror"] {
        let (gateway, generation) = link_owned_gateway();
        gateway
            .client
            .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
            .unwrap();
        let carrier = ConversationId::new();
        capture_from(&gateway.client, carrier, CLAIM_PARTICIPANT, "group-carrier");
        let db = sqlcipher(&gateway.config.database_path);
        db.execute(
            "INSERT OR REPLACE INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-group',?2)",
            rusqlite::params![gateway.config.device_id.to_string(), carrier.to_string()],
        ).unwrap();
        let mut prior = mirrored_acquisition("prior-one-to-one");
        prior.transaction_id = None;
        let prior = gateway.client.begin_mms_acquisition(prior).unwrap();
        assert_eq!(prior.conversation_id, gateway.conversation);
        gateway
            .client
            .complete_mms_acquisition(&prior.acquisition_id)
            .unwrap();
        let mut input = mirrored_acquisition(&format!("suffix-collision-{thread}"));
        input.source.provider_thread_id = Some(thread.into());
        input.recipients.push("+442025550100".into());
        let acquisition = gateway.client.begin_mms_acquisition(input).unwrap();
        // A provider thread keeps its own conversation; only the proof may move a row out of it.
        match thread {
            "thread-group" => assert_eq!(acquisition.conversation_id, carrier),
            "thread-mirror" => assert_eq!(acquisition.conversation_id, gateway.conversation),
            _ => {}
        }
        let stored_before = gateway
            .client
            .messages(acquisition.conversation_id)
            .unwrap()
            .len();
        let completed = gateway
            .client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        assert!(!completed.duplicate, "{thread}");
        assert_eq!(completed.conversation_id, acquisition.conversation_id);
        assert_eq!(
            gateway
                .client
                .messages(acquisition.conversation_id)
                .unwrap()
                .len(),
            stored_before + 1,
            "{thread}"
        );
        let mapped: String = db.query_row("SELECT conversation_id FROM mms_thread_conversations WHERE source_device_id=?1 AND source_generation='phone-install-a' AND subscription_id='android-subscription-7' AND provider_thread_id='thread-mirror'", [gateway.config.device_id.to_string()], |row| row.get(0)).unwrap();
        assert_eq!(mapped, gateway.conversation.to_string());
    }
}

/// A phone that does not report its own number cannot tell a mirrored row's party from itself.
/// The row still belongs to its provider thread's conversation.
#[test]
fn mirrored_row_without_a_known_own_number_stays_in_its_mapped_thread() {
    const PARTY: &str = "+14155552671";
    let gateway = send_proof_gateway();
    let carrier = ConversationId::new();
    capture_from(&gateway.client, carrier, PARTY, "carrier-no-own");
    let db = sqlcipher(&gateway.config.database_path);
    db.execute("INSERT OR REPLACE INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-mirror',?2)", rusqlite::params![gateway.config.device_id.to_string(), carrier.to_string()]).unwrap();
    for row in ["no-own-first", "no-own-second"] {
        let mut input = mirrored_acquisition(row);
        input.sender_address = Some(PARTY.into());
        let acquisition = gateway.client.begin_mms_acquisition(input).unwrap();
        assert_eq!(acquisition.conversation_id, carrier, "{row}");
    }
}

/// Without a proof, only a link delivery that still names a stored text of the same single
/// party places a mirrored row.
#[test]
fn only_a_trusted_link_delivery_routes_an_unproven_one_to_one_mms() {
    const PARTY: &str = "+14155552671";
    for delivery in ["trusted", "conflicted", "unmaterialized"] {
        let gateway = send_proof_gateway();
        gateway
            .client
            .set_mms_own_address("android-subscription-7", OWN_NUMBER)
            .unwrap();
        let chat = ConversationId::new();
        capture_from(&gateway.client, chat, PARTY, "unproven-chat");
        let db = sqlcipher(&gateway.config.database_path);
        let delivered: String = db
            .query_row(
                "SELECT id FROM messages WHERE conversation_id=?1",
                [chat.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,conflicted,recorded_at_ms) VALUES(?1,?2,'link',?3,?4,1)",
            rusqlite::params![
                MIRRORED_MESSAGE_ID,
                chat.to_string(),
                if delivery == "unmaterialized" {
                    "synthetic-not-in-messages"
                } else {
                    delivered.as_str()
                },
                delivery == "conflicted",
            ],
        )
        .unwrap();
        let carrier = ConversationId::new();
        capture_from(&gateway.client, carrier, PARTY, "unproven-carrier");
        db.execute("INSERT OR REPLACE INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-mirror',?2)", rusqlite::params![gateway.config.device_id.to_string(), carrier.to_string()]).unwrap();
        while gateway.client.converge_conversations(100).unwrap() {}
        let mut input = mirrored_acquisition("unproven-mirror");
        input.sender_address = Some(PARTY.into());
        let acquisition = gateway.client.begin_mms_acquisition(input).unwrap();
        let is_trusted = delivery == "trusted";
        assert_eq!(
            acquisition.conversation_id,
            if is_trusted { chat } else { carrier },
            "{delivery}"
        );
        assert_eq!(
            gateway
                .client
                .complete_mms_acquisition(&acquisition.acquisition_id)
                .unwrap()
                .duplicate,
            is_trusted,
            "{delivery}"
        );
    }
}

#[test]
fn pending_mms_reserved_before_link_delivery_reconciles_at_completion_without_rebinding_thread() {
    let mut gateway = send_proof_gateway();
    gateway
        .client
        .set_mms_own_address("android-subscription-7", OWN_NUMBER)
        .unwrap();
    let carrier = ConversationId::new();
    capture_from(
        &gateway.client,
        carrier,
        CLAIM_PARTICIPANT,
        "carrier-pending",
    );
    let db = sqlcipher(&gateway.config.database_path);
    db.execute("INSERT OR REPLACE INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-mirror',?2)", rusqlite::params![gateway.config.device_id.to_string(), carrier.to_string()]).unwrap();
    let acquisition = gateway
        .client
        .begin_mms_acquisition(mirrored_acquisition("pending-mirror"))
        .unwrap();
    assert_eq!(acquisition.conversation_id, carrier);
    assert_eq!(acquisition.state, MmsAcquisitionState::Pending);
    gateway.prove_by_send("sender-pending", 1);
    let RcsLinkOwnershipClaimOutcome::Claimed(ownership) = gateway.claim(1) else {
        panic!("claim failed")
    };
    gateway
        .client
        .ingest_rcs_projected_record(
            gateway.conversation,
            ownership.ownership_generation,
            link_record(),
        )
        .unwrap();
    let before_carrier = gateway.client.messages(carrier).unwrap().len();
    let before_rcs = message_count(&gateway);
    let completed = gateway
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(completed.duplicate);
    assert_eq!(completed.conversation_id, gateway.conversation);
    assert_eq!(
        gateway.client.messages(carrier).unwrap().len(),
        before_carrier
    );
    assert_eq!(message_count(&gateway), before_rcs);
    let mapped: String = db.query_row("SELECT conversation_id FROM mms_thread_conversations WHERE source_device_id=?1 AND source_generation='phone-install-a' AND subscription_id='android-subscription-7' AND provider_thread_id='thread-mirror'", [gateway.config.device_id.to_string()], |row| row.get(0)).unwrap();
    assert_eq!(mapped, carrier.to_string());
}

#[test]
fn active_proof_on_new_conversation_does_not_hide_link_delivery_in_previous_rcs_conversation() {
    let (gateway, generation) = link_owned_gateway();
    let old = gateway.conversation;
    gateway
        .client
        .ingest_rcs_projected_record(old, generation, link_record())
        .unwrap();
    let carrier = ConversationId::new();
    let new_rcs = ConversationId::new();
    capture_from(
        &gateway.client,
        carrier,
        CLAIM_PARTICIPANT,
        "handover-carrier",
    );
    capture_from(&gateway.client, new_rcs, CLAIM_PARTICIPANT, "handover-new");
    let db = sqlcipher(&gateway.config.database_path);
    db.execute("INSERT OR REPLACE INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-mirror',?2)", rusqlite::params![gateway.config.device_id.to_string(), carrier.to_string()]).unwrap();
    db.execute(
        "UPDATE rcs_conversation_mappings SET invalidated_at_ms=1 WHERE peppy_conversation_id=?1",
        [old.to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO rcs_conversation_mappings SELECT ?1,google_conversation_id || '-new',class,proof_version,proof_hash,mapping_revision,verified_at_ms,NULL,NULL FROM rcs_conversation_mappings WHERE peppy_conversation_id=?2", rusqlite::params![new_rcs.to_string(), old.to_string()]).unwrap();
    db.execute("INSERT INTO rcs_mapping_proofs SELECT ?1,mapping_revision,canonical_participant,identity_region,own_identity FROM rcs_mapping_proofs WHERE peppy_conversation_id=?2", rusqlite::params![new_rcs.to_string(), old.to_string()]).unwrap();
    let before: Vec<_> = [old, new_rcs, carrier]
        .iter()
        .map(|id| gateway.client.messages(*id).unwrap().len())
        .collect();
    let acquisition = gateway
        .client
        .begin_mms_acquisition(mirrored_acquisition("handover-mirror"))
        .unwrap();
    assert_eq!(acquisition.conversation_id, old);
    let completed = gateway
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(completed.duplicate);
    assert_eq!(completed.conversation_id, old);
    let after: Vec<_> = [old, new_rcs, carrier]
        .iter()
        .map(|id| gateway.client.messages(*id).unwrap().len())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn mirrored_mms_prefers_proven_chat_over_carrier_thread() {
    for (direction, invalidated) in [
        (Direction::Incoming, false),
        (Direction::Outgoing, false),
        (Direction::Incoming, true),
        (Direction::Outgoing, true),
    ] {
        let (gateway, generation) = link_owned_gateway();
        gateway
            .client
            .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
            .unwrap();
        let carrier = ConversationId::new();
        capture_from(
            &gateway.client,
            carrier,
            CLAIM_PARTICIPANT,
            "carrier-sibling",
        );
        let db = sqlcipher(&gateway.config.database_path);
        db.execute(
            "INSERT OR REPLACE INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-mirror',?2)",
            rusqlite::params![gateway.config.device_id.to_string(), carrier.to_string()],
        ).unwrap();
        if invalidated {
            db.execute("UPDATE rcs_conversation_mappings SET invalidated_at_ms=1 WHERE peppy_conversation_id=?1", [gateway.conversation.to_string()]).unwrap();
        }
        let mut input = mirrored_acquisition("carrier-mirror");
        input.direction = direction;
        if direction == Direction::Outgoing {
            input.sender_address = Some(OWN_NUMBER.into());
            input.recipients = vec![CLAIM_PARTICIPANT.into()];
        }
        let rcs_count = gateway.client.messages(gateway.conversation).unwrap().len();
        let carrier_count = gateway.client.messages(carrier).unwrap().len();
        let acquisition = gateway.client.begin_mms_acquisition(input).unwrap();
        assert_eq!(acquisition.conversation_id, gateway.conversation);
        assert!(
            gateway
                .client
                .complete_mms_acquisition(&acquisition.acquisition_id)
                .unwrap()
                .duplicate
        );
        assert_eq!(
            gateway.client.messages(gateway.conversation).unwrap().len(),
            rcs_count
        );
        assert_eq!(
            gateway.client.messages(carrier).unwrap().len(),
            carrier_count
        );
        let mapped: String = db.query_row("SELECT conversation_id FROM mms_thread_conversations WHERE source_device_id=?1 AND source_generation='phone-install-a' AND subscription_id='android-subscription-7' AND provider_thread_id='thread-mirror'", [gateway.config.device_id.to_string()], |row| row.get(0)).unwrap();
        assert_eq!(mapped, carrier.to_string());
        let mut genuine = mirrored_acquisition("genuine-carrier");
        genuine.transaction_id = None;
        let genuine = gateway.client.begin_mms_acquisition(genuine).unwrap();
        assert_eq!(genuine.conversation_id, carrier);
        assert!(
            !gateway
                .client
                .complete_mms_acquisition(&genuine.acquisition_id)
                .unwrap()
                .duplicate
        );
    }
}

#[test]
fn stale_one_to_one_proof_does_not_make_active_lane_ambiguous() {
    let (gateway, generation) = link_owned_gateway();
    fix_routing_proof_time(&gateway);
    gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
        .unwrap();
    let old = ConversationId::new();
    let db = sqlcipher(&gateway.config.database_path);
    db.execute(
        "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code) SELECT ?1, google_conversation_id || '-old',class,proof_version,proof_hash,mapping_revision,verified_at_ms,1,'stale' FROM rcs_conversation_mappings WHERE peppy_conversation_id=?2",
        rusqlite::params![old.to_string(), gateway.conversation.to_string()],
    ).unwrap();
    db.execute(
        "INSERT INTO rcs_mapping_proofs(peppy_conversation_id,mapping_revision,canonical_participant,identity_region,own_identity) SELECT ?1,mapping_revision,canonical_participant,identity_region,own_identity FROM rcs_mapping_proofs WHERE peppy_conversation_id=?2",
        rusqlite::params![old.to_string(), gateway.conversation.to_string()],
    ).unwrap();
    let route = gateway
        .client
        .route_rcs_provider_row_result(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            wall_clock_ms(),
        ))
        .unwrap();
    assert_eq!(route.route, RcsProviderRowRoute::DetectorRecorded);
    db.execute(
        "DELETE FROM rcs_mapping_proofs WHERE peppy_conversation_id=?1",
        [old.to_string()],
    )
    .unwrap();
    db.execute(
        "DELETE FROM rcs_conversation_mappings WHERE peppy_conversation_id=?1",
        [old.to_string()],
    )
    .unwrap();
    db.execute(
        "UPDATE rcs_conversation_mappings SET invalidated_at_ms=1 WHERE peppy_conversation_id=?1",
        [gateway.conversation.to_string()],
    )
    .unwrap();
    let route = gateway
        .client
        .route_rcs_provider_row_result(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            wall_clock_ms(),
        ))
        .unwrap();
    assert_eq!(route.route, RcsProviderRowRoute::Provider);
    assert_eq!(route.reason, Some(RcsProviderRouteReason::NotLinkOwned));
}

/// Google Messages mirrors chat messages into the phone's message store, and the provider capture
/// stored such rows before the link owned the lane. Those earlier rows must not make the capture
/// take the copy of a message the link has delivered.
#[test]
fn a_mirrored_row_the_link_delivered_is_left_alone_despite_earlier_captured_rows() {
    let (gateway, generation) = link_owned_gateway();
    let earlier = gateway
        .client
        .begin_mms_acquisition(MmsAcquisitionInput {
            transaction_id: Some(mirrored_transaction_id("MxEarlierCopy")),
            imported: true,
            observed_at_ms: 1,
            ..mirrored_acquisition("mirrored-earlier")
        })
        .unwrap();
    gateway
        .client
        .complete_mms_acquisition(&earlier.acquisition_id)
        .unwrap();
    gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
        .unwrap();

    let route = gateway
        .client
        .route_rcs_provider_row(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            wall_clock_ms(),
        ))
        .unwrap();

    assert_eq!(route, RcsProviderRowRoute::DetectorRecorded);
}

/// The capture runs moments after a message lands, sometimes before the link has reported it.
#[test]
fn a_mirrored_row_seconds_old_waits_for_the_link() {
    let (gateway, _generation) = link_owned_gateway();

    fix_routing_proof_time(&gateway);
    let now_ms = 2_000_000_000_000;
    let row = mirrored_row(Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)), now_ms);
    let route = gateway
        .client
        .route_rcs_provider_row_at(row, now_ms)
        .unwrap();

    assert_eq!(route, RcsProviderRowRoute::Defer);
}

#[test]
fn incoming_grace_upper_boundary_is_exclusive_and_future_rows_are_captured() {
    let (gateway, _) = link_owned_gateway();
    fix_routing_proof_time(&gateway);
    let now_ms = 2_000_000_000_000;
    for (age, expected) in [
        (-1, RcsProviderRowRoute::Provider),
        (0, RcsProviderRowRoute::Defer),
        (9_999, RcsProviderRowRoute::Defer),
        (10_000, RcsProviderRowRoute::Provider),
        (10_001, RcsProviderRowRoute::Provider),
    ] {
        let row = mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            now_ms - age,
        );
        assert_eq!(
            gateway
                .client
                .route_rcs_provider_row_at(row, now_ms)
                .unwrap(),
            expected,
            "age {age}"
        );
    }
}

#[test]
fn outgoing_echo_grace_upper_boundary_is_exclusive() {
    let (gateway, _, sent) = link_owned_gateway_with_its_send();
    fix_routing_proof_time(&gateway);
    let now_ms = 2_000_000_000_000;
    sqlcipher(&gateway.config.database_path)
        .execute(
            "INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms) VALUES(?,'tmp-sent',1,?,?,?)",
            rusqlite::params![sent.to_string(), vec![0_u8; 32], CLAIM_GOOGLE_ID, now_ms],
        )
        .unwrap();
    for (age, expected) in [
        (119_999, RcsProviderRowRoute::Defer),
        (120_000, RcsProviderRowRoute::Provider),
        (120_001, RcsProviderRowRoute::Provider),
    ] {
        let row = RcsProviderRow {
            provider_type: 2,
            ..mirrored_row(
                Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
                now_ms - age,
            )
        };
        assert_eq!(
            gateway
                .client
                .route_rcs_provider_row_at(row, now_ms)
                .unwrap(),
            expected,
            "age {age}"
        );
    }
}

/// The link owning a chat does not prove it delivered every message: a copy it has not
/// delivered in time is captured, so a message the link missed is never lost.
#[test]
fn a_mirrored_row_the_link_did_not_deliver_is_captured() {
    let (gateway, _generation) = link_owned_gateway();
    let a_minute_ago = wall_clock_ms() - 60_000;

    let undelivered = gateway
        .client
        .route_rcs_provider_row_result(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            a_minute_ago,
        ))
        .unwrap();
    let unidentified = gateway
        .client
        .route_rcs_provider_row_result(mirrored_row(None, a_minute_ago))
        .unwrap();
    let public_route = gateway
        .client
        .route_rcs_provider_row(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            a_minute_ago,
        ))
        .unwrap();

    assert_eq!(public_route, RcsProviderRowRoute::Provider);
    assert_eq!(
        (undelivered.route, undelivered.reason),
        (
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::LinkLate)
        )
    );
    assert_eq!(
        (unidentified.route, unidentified.reason),
        (
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::Unidentified)
        )
    );
}

/// A row that names the participant, the phone's number and a third number is a group message,
/// even when the third number ends like the phone's own.
#[test]
fn a_row_naming_a_number_that_only_resembles_the_phones_own_is_not_the_participants_chat() {
    let (gateway, _generation) = link_owned_gateway();
    let mut group_row = mirrored_row(None, wall_clock_ms() - 60_000);
    group_row.addresses.push("2025550100".into());

    let route = gateway.client.route_rcs_provider_row(group_row).unwrap();

    assert_eq!(route, RcsProviderRowRoute::Alert);
}

/// Whichever copy of a chat message arrives second is recognised by Google's message id.
#[test]
fn the_capture_does_not_store_a_chat_message_the_link_already_delivered() {
    let (gateway, generation) = link_owned_gateway();
    gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
        .unwrap();
    let delivered = message_count(&gateway);
    let acquisition = gateway
        .client
        .begin_mms_acquisition(mirrored_acquisition("mirrored-after-link"))
        .unwrap();

    let captured = gateway
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();

    assert!(captured.duplicate);
    assert_eq!(captured.conversation_id, gateway.conversation);
    assert_eq!(message_count(&gateway), delivered);
}

/// A mirror identity has no age limit: a copy the link delivered a day earlier is still not stored
/// again when the capture completes it.
#[test]
fn the_capture_does_not_store_a_day_old_chat_message_the_link_delivered() {
    let (gateway, generation) = link_owned_gateway();
    gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
        .unwrap();
    let delivered = message_count(&gateway);
    let day_old = MmsAcquisitionInput {
        observed_at_ms: wall_clock_ms() - 24 * 60 * 60 * 1_000,
        ..mirrored_acquisition("mirrored-day-old")
    };
    let acquisition = gateway.client.begin_mms_acquisition(day_old).unwrap();

    let captured = gateway
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();

    assert!(captured.duplicate);
    assert_eq!(message_count(&gateway), delivered);
}

/// Ownership is decided before age, so a day-old copy for a chat the link does not own is captured.
#[test]
fn a_day_old_mirrored_row_for_a_chat_the_link_does_not_own_is_captured() {
    let gateway = send_proof_gateway();

    let route = gateway
        .client
        .route_rcs_provider_row_result(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            wall_clock_ms() - 24 * 60 * 60 * 1_000,
        ))
        .unwrap();

    assert_eq!(route.route, RcsProviderRowRoute::Provider);
    assert_eq!(route.reason, Some(RcsProviderRouteReason::NotLinkOwned));
}

fn photo() -> RcsIncomingAttachment {
    RcsIncomingAttachment {
        original_index: 0,
        media_type: "image/jpeg".into(),
        display_name: "photo.jpg".into(),
        plaintext_bytes: 1_024,
        too_large: false,
        media_ref: "google-media-ref".into(),
    }
}

/// The two copies of a picture message can hold different media, so neither replaces the other.
#[test]
fn both_copies_of_a_picture_message_are_kept() {
    let (link_first, generation) = link_owned_gateway();
    let with_photo = || RcsProjectedRecord {
        attachments: vec![photo()],
        ..link_record()
    };
    link_first
        .client
        .ingest_rcs_projected_record(link_first.conversation, generation, with_photo())
        .unwrap();
    let delivered = message_count(&link_first);
    let media_row = RcsProviderRow {
        text_only: false,
        ..mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            wall_clock_ms() - 60_000,
        )
    };
    let text_row = mirrored_row(
        Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
        wall_clock_ms() - 60_000,
    );

    let routed_media = link_first
        .client
        .route_rcs_provider_row_result(media_row)
        .unwrap();
    let routed_text = link_first
        .client
        .route_rcs_provider_row_result(text_row)
        .unwrap();
    let acquisition = link_first
        .client
        .begin_mms_acquisition(mirrored_acquisition("mirrored-photo-caption"))
        .unwrap();
    let captured = link_first
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();

    assert_eq!(
        (routed_media.route, routed_media.reason),
        (
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::Media)
        )
    );
    assert_eq!(
        (routed_text.route, routed_text.reason),
        (
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::LinkLate)
        )
    );
    assert!(!captured.duplicate);
    assert_eq!(message_count(&link_first), delivered + 1);

    let (capture_first, generation) = link_owned_gateway();
    let acquisition = capture_first
        .client
        .begin_mms_acquisition(mirrored_acquisition("mirrored-caption-first"))
        .unwrap();
    capture_first
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    let captured = message_count(&capture_first);

    let outcome = capture_first
        .client
        .ingest_rcs_projected_record(capture_first.conversation, generation, with_photo())
        .unwrap();

    assert_eq!(outcome, RcsReceiveOutcome::Inserted);
    assert_eq!(message_count(&capture_first), captured + 1);
}

/// The link's ids are matched to a copy in the phone's store, never to each other: one message
/// naming another message's id among its own is still a message of its own.
#[test]
fn the_link_stores_two_messages_that_share_an_id() {
    let (gateway, generation) = link_owned_gateway();
    let first = RcsProjectedRecord {
        alternate_message_ids: vec![MIRRORED_MESSAGE_ID.into()],
        ..historical_record("123", wall_clock_ms())
    };
    let second = RcsProjectedRecord {
        alternate_message_ids: vec!["123".into(), MIRRORED_MESSAGE_ID.into()],
        ..historical_record("456", wall_clock_ms())
    };
    let before = message_count(&gateway);
    let ingest = |record| {
        gateway
            .client
            .ingest_rcs_projected_record(gateway.conversation, generation, record)
            .unwrap()
    };

    let outcomes = [ingest(first), ingest(second)];
    let shared_id_row = gateway
        .client
        .route_rcs_provider_row_result(mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            wall_clock_ms() - 60_000,
        ))
        .unwrap();

    assert_eq!(outcomes, [RcsReceiveOutcome::Inserted; 2]);
    assert_eq!(message_count(&gateway), before + 2);
    assert_eq!(
        (shared_id_row.route, shared_id_row.reason),
        (
            RcsProviderRowRoute::Provider,
            Some(RcsProviderRouteReason::LinkLate)
        ),
        "an id the link gave two messages cannot say which one a row copies"
    );
}

/// A text the capture stored first, with the gateway that holds it and its ownership generation.
fn captured_first_gateway() -> (SendProofGateway, u64) {
    let (gateway, generation) = link_owned_gateway();
    let acquisition = gateway
        .client
        .begin_mms_acquisition(mirrored_acquisition("mirrored-before-link"))
        .unwrap();
    gateway
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    (gateway, generation)
}

/// Two link messages cannot both be the one text the capture stored: once a second message
/// names the stored copy's id, the id says nothing and the message is kept.
#[test]
fn a_second_link_message_naming_a_captured_id_is_stored() {
    let (gateway, generation) = captured_first_gateway();
    let captured = message_count(&gateway);
    let naming_the_copy = |google_message_id: &str| RcsProjectedRecord {
        alternate_message_ids: vec![MIRRORED_MESSAGE_ID.into()],
        ..historical_record(google_message_id, wall_clock_ms())
    };
    let ingest = |record| {
        gateway
            .client
            .ingest_rcs_projected_record(gateway.conversation, generation, record)
            .unwrap()
    };

    let outcomes = [
        ingest(naming_the_copy("123")),
        ingest(naming_the_copy("456")),
    ];

    assert_eq!(
        outcomes,
        [RcsReceiveOutcome::Duplicate, RcsReceiveOutcome::Inserted]
    );
    assert_eq!(message_count(&gateway), captured + 1);
}

/// Google reports a delivery status with the message. For a text the capture holds as an
/// ordinary message there is nothing to apply it to, and that must not stop history recovery.
#[test]
fn a_status_for_a_text_left_to_the_capture_is_accepted_and_recovery_goes_on() {
    let (gateway, generation) = captured_first_gateway();
    let record = link_record();
    let status = RcsStatusApplication {
        google_message_id: record.google_message_id.clone(),
        google_conversation_id: record.google_conversation_id.clone(),
        tmp_id: None,
        status: RcsProjectedStatus::Sent,
    };
    let unknown_message = RcsStatusApplication {
        google_message_id: "never-reported".into(),
        ..status.clone()
    };
    let recorded = gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, record)
        .unwrap();

    let apply = |application| {
        gateway
            .client
            .apply_rcs_projected_status(gateway.conversation, generation, application)
            .unwrap()
    };
    let outcomes = [apply(status), apply(unknown_message)];
    let recovery = gateway
        .client
        .complete_rcs_recovery(gateway.conversation, generation, wall_clock_ms())
        .unwrap();

    assert_eq!(recorded, RcsReceiveOutcome::Duplicate);
    assert_eq!(
        outcomes,
        [
            RcsReceiveOutcome::StatusUnchanged,
            RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict)
        ]
    );
    assert_eq!(recovery, RcsRecoveryOutcome::Recorded);
}

/// The copy of a text Peppy itself just sent waits for the link to report that text back, so
/// the capture does not store it as a second message.
#[test]
fn the_copy_of_a_text_peppy_just_sent_waits_for_the_link_to_report_it() {
    let (gateway, generation, sent) = link_owned_gateway_with_its_send();
    fix_routing_proof_time(&gateway);
    let now_ms = 2_000_000_000_000;
    sqlcipher(&gateway.config.database_path)
        .execute(
            "INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms) VALUES(?,'tmp-sent',1,?,?,?)",
            rusqlite::params![sent.to_string(), vec![0_u8; 32], CLAIM_GOOGLE_ID, now_ms],
        )
        .unwrap();
    let half_a_minute_old = |provider_type| RcsProviderRow {
        provider_type,
        ..mirrored_row(
            Some(mirrored_transaction_id(MIRRORED_MESSAGE_ID)),
            now_ms - 30_000,
        )
    };
    let (sent_box, inbox) = (2, 1);
    let route = |row| {
        gateway
            .client
            .route_rcs_provider_row_at(row, now_ms)
            .unwrap()
    };

    let before_echo = [
        route(half_a_minute_old(sent_box)),
        route(half_a_minute_old(inbox)),
    ];
    let echo = RcsProjectedRecord {
        direction: Direction::Outgoing,
        tmp_id: Some("tmp-sent".into()),
        ..link_record()
    };
    let echoed = gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, echo)
        .unwrap();
    let after_echo = route(half_a_minute_old(sent_box));

    assert_eq!(
        before_echo,
        [RcsProviderRowRoute::Defer, RcsProviderRowRoute::Provider]
    );
    assert_eq!(echoed, RcsReceiveOutcome::OutgoingMatched);
    assert_eq!(after_echo, RcsProviderRowRoute::DetectorRecorded);
}

#[test]
fn the_link_does_not_store_a_chat_message_the_capture_already_took() {
    let (gateway, generation) = captured_first_gateway();
    let captured = message_count(&gateway);

    let outcome = gateway
        .client
        .ingest_rcs_projected_record(gateway.conversation, generation, link_record())
        .unwrap();

    assert_eq!(outcome, RcsReceiveOutcome::Duplicate);
    assert_eq!(message_count(&gateway), captured);
}

/// A receive context fetched while the thread was the participant's alone must not be usable
/// after the thread gained someone else and only a send has proven the chat since.
#[test]
fn a_receive_context_fetched_earlier_cannot_ingest_once_the_thread_lost_its_guard() {
    let mut gateway = send_proof_gateway();
    gateway.prove_by_send("sender-a", 1);
    let RcsLinkOwnershipClaimOutcome::Claimed(ownership) = gateway.claim(1) else {
        panic!("the participant's own thread opens a lane");
    };
    capture_from(
        &gateway.client,
        gateway.conversation,
        THIRD_PARTY,
        "third-party-row",
    );
    gateway.prove_by_send("sender-b", 2);

    let ingested = gateway
        .client
        .ingest_rcs_projected_record(
            gateway.conversation,
            ownership.ownership_generation,
            historical_record("after-guard-loss", 2_000),
        )
        .unwrap();
    let progressed = gateway
        .client
        .complete_rcs_recovery(gateway.conversation, ownership.ownership_generation, 2_000)
        .unwrap();

    assert_eq!(
        ingested,
        RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven)
    );
    assert_eq!(
        progressed,
        RcsRecoveryOutcome::Rejected(RcsReceiveCode::ConversationUnproven)
    );
}

#[test]
fn a_send_proof_does_not_reopen_a_lane_whose_thread_gained_another_party() {
    let mut gateway = send_proof_gateway();
    gateway.prove_by_send("sender-a", 1);
    assert!(matches!(
        gateway.claim(1),
        RcsLinkOwnershipClaimOutcome::Claimed(_)
    ));
    capture_from(
        &gateway.client,
        gateway.conversation,
        THIRD_PARTY,
        "third-party-row",
    );

    gateway.prove_by_send("sender-b", 2);

    assert_eq!(gateway.owned_lanes(), 0);
    assert_eq!(
        gateway.client.rcs_receive_context(CLAIM_GOOGLE_ID).unwrap(),
        None
    );
}

fn claimed(outcome: RcsLinkOwnershipClaimOutcome) -> RcsOwnership {
    match outcome {
        RcsLinkOwnershipClaimOutcome::Claimed(value) => value,
        RcsLinkOwnershipClaimOutcome::Refused => panic!("claim refused"),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn historical_record(google_message_id: &str, sent_at_ms: i64) -> RcsProjectedRecord {
    RcsProjectedRecord {
        google_message_id: google_message_id.into(),
        google_conversation_id: CLAIM_GOOGLE_ID.into(),
        direction: Direction::Incoming,
        body: "history".into(),
        sent_at_ms: Some(sent_at_ms),
        tmp_id: None,
        rcs_reported: false,
        e2ee_reported: None,
        alternate_message_ids: Vec::new(),
        attachments: Vec::new(),
    }
}

/// Unlocked variant of `claim_client` with a current gateway, so ingest and context writes run.
fn unlocked_claim_client() -> (tempfile::TempDir, Client, ConversationId, ClientConfig) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-claim-unlocked", &vault);
    let client = unlocked(&config, &vault);
    let conversation = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: CLAIM_PARTICIPANT.into(),
            body: String::new(),
            provider_message_id: Some("claim-provider".into()),
            imported: true,
        })
        .unwrap()
        .conversation_id;
    let now = now_ms();
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 2,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[],
            now,
        )
        .unwrap();
    (directory, client, conversation, config)
}

#[test]
fn claim_changed_google_id_begins_a_fenced_generation() {
    let (directory, client, conversation, config) = unlocked_claim_client();
    verify_claim_mapping(&client, conversation, 1);
    let first = claimed(
        client
            .claim_rcs_link_ownership(claim_request(conversation))
            .unwrap(),
    );

    client
        .invalidate_rcs_context_for_google_event(
            conversation,
            CLAIM_GOOGLE_ID,
            RcsContextExpectation {
                ownership_generation: first.ownership_generation,
                link_generation: 4,
                session_generation: 7,
                context_revision: 1,
            },
            None,
        )
        .unwrap();
    client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: CLAIM_PARTICIPANT.into(),
            body: String::new(),
            provider_message_id: Some("claim-provider-two".into()),
            imported: true,
        })
        .unwrap();
    let mut observation = claim_observation(CLAIM_PARTICIPANT, 2);
    observation.google_conversation_id = CLAIM_GOOGLE_ID_TWO.into();
    observation.context_revision = 2;
    observation.native_evidence.lifetime.context_revision = 2;
    observation.carrier_binding.route_context_revision = 2;
    let outcome = client.verify_rcs_mapping(&observation, 1_000).unwrap();
    assert!(
        matches!(outcome, RcsMappingOutcome::Mapped(_)),
        "{outcome:?}"
    );
    let source = directory.path().join("remap-photo.jpg");
    std::fs::write(&source, b"picture").unwrap();
    let attachment = client
        .prepare_attachment(&source, "image/jpeg", "photo.jpg")
        .unwrap();
    let queued = client
        .queue_mms(
            OutgoingMms {
                conversation_id: conversation,
                recipients: vec![CLAIM_PARTICIPANT.into()],
                body: String::new(),
                attachment_ids: vec![attachment.attachment_id],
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
        "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?,0,?,'committed','remap-tmp')",
        rusqlite::params![queued.command_id.to_string(), attachment.attachment_id.to_string()],
    ).unwrap();
    db.execute(
        "INSERT INTO rcs_media_tmp_dedup(google_tmp_id,command_id,attachment_index) VALUES('remap-tmp',?,0)",
        [queued.command_id.to_string()],
    ).unwrap();
    db.execute(
        "INSERT INTO rcs_media_send_status(message_id,attachment_index,state) VALUES(?,0,'sending')",
        [queued.message_id.to_string()],
    ).unwrap();
    db.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?)",
        rusqlite::params![
            format!("rcs-media-target:{}:0", queued.command_id),
            CLAIM_GOOGLE_ID_TWO
        ],
    )
    .unwrap();
    drop(db);
    let mut media = historical_record("remap-media", now_ms());
    media.google_conversation_id = CLAIM_GOOGLE_ID_TWO.into();
    media.direction = Direction::Outgoing;
    media.tmp_id = Some("remap-tmp".into());
    media.attachments = vec![RcsIncomingAttachment {
        original_index: 0,
        media_type: "image/jpeg".into(),
        display_name: "photo.jpg".into(),
        plaintext_bytes: 7,
        too_large: false,
        media_ref: "ref".into(),
    }];
    assert_eq!(
        client
            .ingest_rcs_projected_record(conversation, first.ownership_generation, media.clone())
            .unwrap(),
        RcsReceiveOutcome::Rejected(RcsReceiveCode::ConversationUnproven)
    );
    let db = sqlcipher(&config.database_path);
    let provider = serde_json::to_string(&(CLAIM_GOOGLE_ID_TWO, "remap-media")).unwrap();
    db.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?)",
        rusqlite::params![format!("rcs-media-proof-provider:{provider}"), "remap-tmp"],
    )
    .unwrap();
    db.execute(
        "INSERT INTO metadata(k,v) VALUES(?,?)",
        rusqlite::params![
            format!("rcs-media-proof-slot:{}:0", queued.command_id),
            provider
        ],
    )
    .unwrap();
    drop(db);
    let status = RcsStatusApplication {
        google_message_id: "remap-media".into(),
        google_conversation_id: CLAIM_GOOGLE_ID_TWO.into(),
        tmp_id: None,
        status: RcsProjectedStatus::Sent,
    };
    assert_eq!(
        client
            .apply_rcs_projected_status(conversation, first.ownership_generation, status.clone())
            .unwrap(),
        RcsReceiveOutcome::StatusUnchanged
    );
    assert_eq!(
        client.rcs_receive_context(CLAIM_GOOGLE_ID_TWO).unwrap(),
        None
    );
    assert!(
        client
            .rcs_link_owned_conversations()
            .unwrap()
            .iter()
            .all(|context| context.conversation_id != conversation)
    );
    let mismatched_owner = client
        .route_rcs_provider_row_result(RcsProviderRow {
            provider_row_id: 700,
            provider_thread_id: 7,
            provider_type: 1,
            observed_at_ms: now_ms(),
            transaction_id: None,
            addresses: vec![CLAIM_PARTICIPANT.into()],
            restricted: true,
            text_only: true,
        })
        .unwrap();
    assert_eq!(mismatched_owner.route, RcsProviderRowRoute::Provider);
    assert_eq!(
        mismatched_owner.reason,
        Some(RcsProviderRouteReason::NotLinkOwned)
    );

    client
        .record_rcs_recovery_progress(conversation, first.ownership_generation, 1, "old-cursor")
        .unwrap();

    let before = now_ms();
    let mut request = claim_request(conversation);
    request.google_conversation_id = CLAIM_GOOGLE_ID_TWO.into();
    request.mapping_revision = 2;
    request.expected_context_revision = 2;
    let second = claimed(client.claim_rcs_link_ownership(request).unwrap());
    assert_eq!(
        client
            .ingest_rcs_projected_record(conversation, second.ownership_generation, media)
            .unwrap(),
        RcsReceiveOutcome::OutgoingMatched
    );
    assert_eq!(
        client
            .apply_rcs_projected_status(conversation, second.ownership_generation, status)
            .unwrap(),
        RcsReceiveOutcome::StatusApplied
    );
    assert!(second.ownership_generation > first.ownership_generation);
    assert!(second.proof_time_ms >= before - 15 * 60 * 1_000);
    assert_eq!(
        recovery_json(&config, conversation),
        serde_json::json!({
            "v": 1,
            "watermark_ms": second.proof_time_ms,
            "resume_hint": null,
            "incomplete": false
        })
    );

    assert_eq!(
        client
            .ingest_rcs_projected_observation(
                conversation,
                first.ownership_generation,
                historical_record("stale-old", now_ms()),
                RcsObservationProvenance::Live
            )
            .unwrap(),
        RcsReceiveOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(
        client
            .record_rcs_link_identity(
                conversation,
                first.ownership_generation,
                "stale-old",
                CLAIM_GOOGLE_ID
            )
            .unwrap(),
        RcsIdentityOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
    assert_eq!(
        client
            .record_rcs_recovery_progress(conversation, first.ownership_generation, 2, "stale")
            .unwrap(),
        RcsRecoveryOutcome::Rejected(RcsReceiveCode::OwnershipStale)
    );
}

#[test]
fn claim_initial_floor_accepts_recent_history_and_rejects_older_provider_floor() {
    let (_directory, client, conversation, _config) = unlocked_claim_client();
    verify_claim_mapping(&client, conversation, 1);
    let ownership = claimed(
        client
            .claim_rcs_link_ownership(claim_request(conversation))
            .unwrap(),
    );
    let recent = now_ms() - 5 * 60 * 1_000;

    assert_eq!(
        client
            .ingest_rcs_projected_observation(
                conversation,
                ownership.ownership_generation,
                historical_record("recent", recent),
                RcsObservationProvenance::Historical,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
    assert_eq!(
        client
            .ingest_rcs_projected_observation(
                conversation,
                ownership.ownership_generation,
                historical_record("older-than-window", ownership.proof_time_ms - 1),
                RcsObservationProvenance::Historical,
            )
            .unwrap(),
        RcsReceiveOutcome::Rejected(RcsReceiveCode::ProviderFloor)
    );
}

#[test]
fn cutover_alert_read_reports_only_ambiguous_provider_windows() {
    let (_directory, client, conversation, _config) = client();
    assert_eq!(
        client.rcs_cutover_alerts().unwrap(),
        RcsCutoverAlerts {
            count: 0,
            conversation_ids: vec![]
        }
    );
    let clean = ConversationId::new();
    client.begin_rcs_link_ownership(clean, 10).unwrap();
    assert!(
        !client
            .begin_rcs_unlink_cutover(clean)
            .unwrap()
            .ambiguous_detector_alert
    );
    assert_eq!(client.rcs_cutover_alerts().unwrap().count, 0);

    let link = client.begin_rcs_link_ownership(conversation, 10).unwrap();
    client
        .record_rcs_provider_detector(
            conversation,
            link.ownership_generation,
            RcsProviderDetector {
                provider_row_id: 11,
                provider_thread_id: 2,
                provider_type: 132,
                observed_at_ms: 101,
                observed_generation: link.ownership_generation,
            },
        )
        .unwrap();
    assert!(
        client
            .begin_rcs_unlink_cutover(conversation)
            .unwrap()
            .ambiguous_detector_alert
    );
    assert_eq!(
        client.rcs_cutover_alerts().unwrap(),
        RcsCutoverAlerts {
            count: 1,
            conversation_ids: vec![conversation]
        }
    );
}

#[test]
fn cutover_to_provider_deletes_link_owner_and_recovery_state() {
    let (_directory, client, conversation, config) = unlocked_claim_client();
    verify_claim_mapping(&client, conversation, 1);
    claimed(
        client
            .claim_rcs_link_ownership(claim_request(conversation))
            .unwrap(),
    );
    let connection = sqlcipher(&config.database_path);
    let key = format!("rcs_link_owner_google:{conversation}");
    let recovery_key = format!("rcs_recovery:{conversation}");
    let stored = |connection: &Connection, key: &str| -> Option<String> {
        connection
            .query_row("SELECT v FROM metadata WHERE k=?", [key], |row| row.get(0))
            .optional()
            .unwrap()
    };
    assert_eq!(stored(&connection, &key).as_deref(), Some(CLAIM_GOOGLE_ID));
    assert!(stored(&connection, &recovery_key).is_some());
    client.begin_rcs_unlink_cutover(conversation).unwrap();
    assert_eq!(stored(&connection, &key), None);
    assert_eq!(stored(&connection, &recovery_key), None);
}

#[test]
fn missing_or_corrupt_recovery_state_falls_back_to_the_proof_floor() {
    let (_directory, client, conversation, config) = unlocked_claim_client();
    verify_claim_mapping(&client, conversation, 1);
    let owned = claimed(
        client
            .claim_rcs_link_ownership(claim_request(conversation))
            .unwrap(),
    );
    let connection = sqlcipher(&config.database_path);
    let recovery_key = format!("rcs_recovery:{conversation}");
    let floor = RcsRecoveryState {
        watermark_ms: owned.proof_time_ms,
        resume_hint: None,
        incomplete: true,
    };
    for stored in [None, Some("not json")] {
        connection
            .execute("DELETE FROM metadata WHERE k=?", [&recovery_key])
            .unwrap();
        if let Some(value) = stored {
            connection
                .execute(
                    "INSERT INTO metadata(k,v) VALUES(?,?)",
                    [recovery_key.as_str(), value],
                )
                .unwrap();
        }
        let enumerated = client.rcs_link_owned_conversations().unwrap();
        assert_eq!(owned_recovery(&enumerated, conversation), &floor);
        assert_eq!(
            client
                .rcs_receive_context(CLAIM_GOOGLE_ID)
                .unwrap()
                .unwrap()
                .recovery,
            floor
        );
    }
    assert_eq!(
        client
            .complete_rcs_recovery(
                conversation,
                owned.ownership_generation,
                owned.proof_time_ms + 10
            )
            .unwrap(),
        RcsRecoveryOutcome::Recorded
    );
    assert_eq!(
        recovery_json(&config, conversation)["watermark_ms"],
        owned.proof_time_ms + 10
    );
}

fn owned_recovery(
    contexts: &[RcsReceiveContext],
    conversation: ConversationId,
) -> &RcsRecoveryState {
    &contexts
        .iter()
        .find(|context| context.conversation_id == conversation)
        .unwrap()
        .recovery
}

#[test]
fn link_owned_context_exposes_watermark_and_resume_hint() {
    let (_directory, client, conversation, _config) = unlocked_claim_client();
    verify_claim_mapping(&client, conversation, 1);
    let owned = claimed(
        client
            .claim_rcs_link_ownership(claim_request(conversation))
            .unwrap(),
    );
    client
        .record_rcs_recovery_progress(
            conversation,
            owned.ownership_generation,
            owned.proof_time_ms + 500,
            "page-cursor",
        )
        .unwrap();
    let expected = RcsRecoveryState {
        watermark_ms: owned.proof_time_ms,
        resume_hint: Some(RcsResumeHint {
            target_ms: owned.proof_time_ms + 500,
            cursor: "page-cursor".into(),
        }),
        incomplete: true,
    };
    let enumerated = client
        .rcs_link_owned_conversations()
        .unwrap()
        .into_iter()
        .find(|context| context.conversation_id == conversation)
        .unwrap();
    assert_eq!(enumerated.recovery, expected);
    assert_eq!(
        client
            .rcs_receive_context(CLAIM_GOOGLE_ID)
            .unwrap()
            .unwrap()
            .recovery,
        expected
    );
}

/// The peer of a 1:1 creation. A creation needs an E.164 identity, unlike the claim fixtures.
const CREATION_PARTICIPANT: &str = "+14155552671";

/// The clock for `create_and_claim_rcs_conversation`. The observations in these tests are dated
/// 1_000, so they are fresh at this instant, and the creation floor comes from the gateway's
/// wall-clock link time.
const CREATION_NOW_MS: i64 = 1_000;

/// A linked gateway whose initial replay is caught up, with no conversations yet.
fn creation_gateway(name: &str) -> (tempfile::TempDir, Client, ClientConfig) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, name, &vault);
    let client = common::unlocked(&config, &vault);
    publish_current_gateway(&client, &config);
    let now = wall_clock_ms();
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    catch_up_initial_replay(&client, 0);
    (directory, client, config)
}

fn creation_input(record: RcsProjectedRecord) -> RcsCreateObservationInput {
    RcsCreateObservationInput {
        record,
        reply_to_google_message_id: None,
        status: None,
    }
}

fn creation_request(
    live_record: Option<RcsProjectedRecord>,
    first_page: Option<RcsCreateFirstPage>,
) -> RcsCreateAndClaimRequest {
    RcsCreateAndClaimRequest {
        observation: claim_observation(CREATION_PARTICIPANT, 1),
        expected_lifecycle_generation: 1,
        expected_link_generation: 4,
        expected_session_generation: 7,
        expected_context_revision: 1,
        live_record: live_record.map(creation_input),
        first_page,
    }
}

fn metadata_value(config: &ClientConfig, key: &str) -> Option<String> {
    sqlcipher(&config.database_path)
        .query_row("SELECT v FROM metadata WHERE k=?", [key], |row| row.get(0))
        .optional()
        .unwrap()
}

fn table_count(config: &ClientConfig, table: &str) -> i64 {
    sqlcipher(&config.database_path)
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn create_and_claim_stores_the_live_and_history_records_and_reports_the_enqueue() {
    let (_directory, client, config) = creation_gateway("rcs-create-created");
    let now = wall_clock_ms();
    let page = RcsCreateFirstPage {
        records: vec![creation_input(historical_record(
            "page-message",
            now - 2_000,
        ))],
        has_more: false,
        next_cursor: None,
        newest_ms: Some(now - 2_000),
    };
    let outcome = client
        .create_and_claim_rcs_conversation(
            creation_request(
                Some(historical_record("live-message", now - 1_000)),
                Some(page),
            ),
            CREATION_NOW_MS,
        )
        .unwrap();
    let RcsCreateAndClaimOutcome::Created {
        conversation_id,
        ownership_generation,
        needs_more_recovery,
        media_receive_needed,
        outbox_enqueued,
        ..
    } = outcome
    else {
        panic!("expected a created conversation, got {outcome:?}");
    };
    assert_eq!(ownership_generation, 1);
    assert!(!needs_more_recovery);
    assert!(!media_receive_needed);
    assert!(outbox_enqueued);
    assert_eq!(client.messages(conversation_id).unwrap().len(), 2);
    let address_rows: i64 = sqlcipher(&config.database_path)
        .query_row(
            "SELECT COUNT(*) FROM addresses WHERE conversation_id=?",
            [conversation_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(address_rows >= 1);
}

#[test]
fn create_without_recent_messages_writes_nothing() {
    let (_directory, client, config) = creation_gateway("rcs-create-none");
    let before = metadata_value(&config, "rcs_mapping_context_v1");
    let stale = wall_clock_ms() - 3 * 60 * 60 * 1_000;
    let outcome = client
        .create_and_claim_rcs_conversation(
            creation_request(Some(historical_record("stale-live", stale)), None),
            CREATION_NOW_MS,
        )
        .unwrap();
    assert_eq!(outcome, RcsCreateAndClaimOutcome::NoRecentMessages);
    for table in [
        "messages",
        "addresses",
        "rcs_conversation_mappings",
        "rcs_lane_ownership",
    ] {
        assert_eq!(table_count(&config, table), 0, "{table}");
    }
    assert_eq!(metadata_value(&config, "rcs_mapping_context_v1"), before);
}

#[test]
fn create_waits_until_the_initial_replay_is_caught_up() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-create-not-ready", &vault);
    let client = common::unlocked(&config, &vault);
    publish_current_gateway(&client, &config);
    let now = wall_clock_ms();
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    let outcome = client
        .create_and_claim_rcs_conversation(
            creation_request(Some(historical_record("live", now - 1_000)), None),
            CREATION_NOW_MS,
        )
        .unwrap();
    assert_eq!(outcome, RcsCreateAndClaimOutcome::NotReady);
    assert_eq!(table_count(&config, "messages"), 0);
}

#[test]
fn create_reports_an_already_resolved_thread_and_writes_nothing() {
    let (_directory, client, config) = creation_gateway("rcs-create-resolved");
    let existing = ConversationId::new();
    capture_from(&client, existing, CREATION_PARTICIPANT, "participant-row");
    let messages_before = table_count(&config, "messages");
    let now = wall_clock_ms();
    let outcome = client
        .create_and_claim_rcs_conversation(
            creation_request(Some(historical_record("live", now - 1_000)), None),
            CREATION_NOW_MS,
        )
        .unwrap();
    assert_eq!(
        outcome,
        RcsCreateAndClaimOutcome::AlreadyResolved {
            conversation_id: existing
        }
    );
    assert_eq!(table_count(&config, "messages"), messages_before);
    assert_eq!(table_count(&config, "rcs_conversation_mappings"), 0);
}

#[test]
fn ingest_progress_reports_outbox_growth_and_leaves_unchanged_duplicates_quiet() {
    let (gateway, generation) = link_owned_gateway();
    let now = wall_clock_ms();
    let record = RcsProjectedRecord {
        direction: Direction::Incoming,
        ..historical_record("progress-incoming", now - 1_000)
    };
    let (outcome, enqueued) = gateway
        .client
        .ingest_rcs_receive_observation_replying_with_progress(
            gateway.conversation,
            generation,
            record.clone(),
            None,
            RcsObservationProvenance::Live,
            None,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Inserted);
    assert!(enqueued);

    let (outcome, enqueued) = gateway
        .client
        .ingest_rcs_receive_observation_replying_with_progress(
            gateway.conversation,
            generation,
            record.clone(),
            None,
            RcsObservationProvenance::Live,
            None,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Duplicate);
    assert!(!enqueued);

    let reported = RcsProjectedRecord {
        rcs_reported: true,
        ..record
    };
    let (outcome, enqueued) = gateway
        .client
        .ingest_rcs_receive_observation_replying_with_progress(
            gateway.conversation,
            generation,
            reported,
            None,
            RcsObservationProvenance::Live,
            None,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Duplicate);
    assert!(enqueued);
}

#[test]
fn status_progress_reports_outbox_only_when_the_status_is_stored() {
    let (gateway, generation) = link_owned_gateway();
    let now = wall_clock_ms();
    let outgoing = RcsProjectedRecord {
        direction: Direction::Outgoing,
        ..historical_record("progress-outgoing", now - 1_000)
    };
    gateway
        .client
        .ingest_rcs_receive_observation_replying_with_progress(
            gateway.conversation,
            generation,
            outgoing,
            None,
            RcsObservationProvenance::Live,
            None,
        )
        .unwrap();
    let application = RcsStatusApplication {
        google_message_id: "progress-outgoing".into(),
        google_conversation_id: CLAIM_GOOGLE_ID.into(),
        tmp_id: None,
        status: RcsProjectedStatus::Delivered,
    };
    let (outcome, enqueued) = gateway
        .client
        .apply_rcs_projected_status_with_progress(
            gateway.conversation,
            generation,
            application.clone(),
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::StatusApplied);
    assert!(enqueued);

    let (outcome, enqueued) = gateway
        .client
        .apply_rcs_projected_status_with_progress(gateway.conversation, generation, application)
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::StatusUnchanged);
    assert!(!enqueued);
}

#[test]
fn create_refuses_a_google_thread_that_already_maps_to_another_peer() {
    let (_directory, client, config) = creation_gateway("rcs-create-conflict");
    let now = wall_clock_ms();
    let first = client
        .create_and_claim_rcs_conversation(
            creation_request(Some(historical_record("first-live", now - 1_000)), None),
            CREATION_NOW_MS,
        )
        .unwrap();
    assert!(matches!(first, RcsCreateAndClaimOutcome::Created { .. }));
    let mappings_before = table_count(&config, "rcs_conversation_mappings");
    let mut second = creation_request(Some(historical_record("second-live", now - 1_000)), None);
    second.observation = claim_observation("+14155552672", 1);
    let outcome = client
        .create_and_claim_rcs_conversation(second, CREATION_NOW_MS)
        .unwrap();
    assert_eq!(
        outcome,
        RcsCreateAndClaimOutcome::Refused {
            code: peppy_client_core::RcsMappingRefusal::MappingConflict.code()
        }
    );
    assert_eq!(
        table_count(&config, "rcs_conversation_mappings"),
        mappings_before
    );
}

#[test]
fn create_and_claim_resolves_live_reply_to_first_page_parent_and_keeps_live_provenance() {
    let (_directory, client, _config) = creation_gateway("rcs-create-reply");
    let now = wall_clock_ms();
    let mut request = creation_request(
        Some(historical_record("reply-1", now - 1_000)),
        Some(RcsCreateFirstPage {
            records: vec![
                creation_input(historical_record("parent-1", now - 2_000)),
                creation_input(historical_record("reply-1", now - 1_000)),
            ],
            has_more: false,
            next_cursor: None,
            newest_ms: Some(now - 1_000),
        }),
    );
    request.live_record = Some(RcsCreateObservationInput {
        reply_to_google_message_id: Some("parent-1".into()),
        ..creation_input(historical_record("reply-1", now - 1_000))
    });
    let outcome = client
        .create_and_claim_rcs_conversation(request, CREATION_NOW_MS)
        .unwrap();
    let RcsCreateAndClaimOutcome::Created {
        conversation_id, ..
    } = outcome
    else {
        panic!("expected a created conversation, got {outcome:?}");
    };
    let messages = client.messages(conversation_id).unwrap();
    assert_eq!(messages.len(), 2);
    let reply = messages
        .iter()
        .find(|message| message.payload.reply_to.is_some())
        .expect("the live reply is stored with its reply target");
    let parent = messages
        .iter()
        .find(|message| Some(message.payload.record.message_id) == reply.payload.reply_to)
        .expect("the reply target is stored");
    assert!(parent.payload.reply_to.is_none());
    assert!(parent.payload.imported);
    assert!(parent.seen);
    assert!(!reply.payload.imported);
    assert!(!reply.seen);
}

#[test]
fn create_refuses_a_google_thread_with_an_invalidated_mapping() {
    let (_directory, client, config) = creation_gateway("rcs-create-invalidated");
    sqlcipher(&config.database_path)
        .execute(
            "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code) VALUES(?1,?2,'one_to_one',1,zeroblob(32),1,1,2,'context_changed')",
            [ConversationId::new().to_string(), CLAIM_GOOGLE_ID.to_string()],
        )
        .unwrap();
    let outcome = client
        .create_and_claim_rcs_conversation(
            creation_request(
                Some(historical_record(
                    "invalidated-live",
                    wall_clock_ms() - 1_000,
                )),
                None,
            ),
            CREATION_NOW_MS,
        )
        .unwrap();
    assert_eq!(
        outcome,
        RcsCreateAndClaimOutcome::Refused {
            code: peppy_client_core::RcsMappingRefusal::MappingConflict.code()
        }
    );
    assert_eq!(table_count(&config, "messages"), 0);
}

#[test]
fn create_refuses_a_google_thread_with_retained_message_identities() {
    let (_directory, client, config) = creation_gateway("rcs-create-identities");
    sqlcipher(&config.database_path)
        .execute(
            "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES('retained-message',?1,?2,1,NULL)",
            [CLAIM_GOOGLE_ID.to_string(), ConversationId::new().to_string()],
        )
        .unwrap();
    let outcome = client
        .create_and_claim_rcs_conversation(
            creation_request(
                Some(historical_record("retained-live", wall_clock_ms() - 1_000)),
                None,
            ),
            CREATION_NOW_MS,
        )
        .unwrap();
    assert_eq!(
        outcome,
        RcsCreateAndClaimOutcome::Refused {
            code: peppy_client_core::RcsMappingRefusal::MappingConflict.code()
        }
    );
    assert_eq!(table_count(&config, "messages"), 0);
}
