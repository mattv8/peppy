#[path = "common/mod.rs"]
mod common;

use common::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::time::{SystemTime, UNIX_EPOCH};

const PEER: &str = "+18018649994";
const GOOGLE: &str = "google-conversation";
const DAY: i64 = 24 * 60 * 60 * 1_000;
const WINDOW: i64 = 15 * 60 * 1_000;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn sql(config: &ClientConfig) -> Connection {
    let conn = Connection::open(&config.database_path).unwrap();
    conn.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    conn
}

fn meta(config: &ClientConfig, key: &str) -> Option<String> {
    sql(config)
        .query_row("SELECT v FROM metadata WHERE k=?", [key], |r| r.get(0))
        .optional()
        .unwrap()
}

fn set_meta(config: &ClientConfig, key: &str, value: &str) {
    sql(config)
        .execute(
            "INSERT OR REPLACE INTO metadata(k,v) VALUES (?,?)",
            params![key, value],
        )
        .unwrap();
}

fn counts(config: &ClientConfig) -> Vec<i64> {
    let conn = sql(config);
    [
        "messages",
        "addresses",
        "rcs_conversation_mappings",
        "rcs_lane_ownership",
        "outbox",
    ]
    .iter()
    .map(|table| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    })
    .collect()
}

fn rows(config: &ClientConfig, table: &str) -> Vec<Vec<rusqlite::types::Value>> {
    let conn = sql(config);
    let mut statement = conn
        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
        .unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            (0..columns).map(|column| row.get(column)).collect()
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    vault: Vault,
    config: ClientConfig,
    client: Client,
    now: i64,
}

impl Fixture {
    fn new(linked_since: i64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let config = config(&dir, "gateway", &vault);
        let client = unlocked(&config, &vault);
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
                    linked_since_ms: Some(linked_since),
                },
                &[],
                now,
            )
            .unwrap();
        client
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
            .unwrap();
        catch_up_initial_replay(&client, 0);
        set_meta(
            &config,
            &format!("rcs_linked_since_v1/{}", config.device_id),
            &linked_since.to_string(),
        );
        Self {
            _dir: dir,
            vault,
            config,
            client,
            now,
        }
    }

    fn resolve(&self, at: i64) -> RcsBootstrapResolution {
        self.client
            .resolve_rcs_bootstrap_candidates(
                &[RcsBootstrapCandidate {
                    participant_identity: PEER,
                    google_conversation_id: GOOGLE,
                    last_message_ms: Some(at),
                    live_trigger_sent_at_ms: None,
                }],
                self.now,
            )
            .unwrap()
            .remove(0)
    }

    fn create(
        &self,
        live: Option<RcsProjectedRecord>,
        page: Option<RcsCreateFirstPage>,
    ) -> RcsCreateAndClaimOutcome {
        self.create_inputs(live.map(input), page)
    }

    fn create_inputs(
        &self,
        live: Option<RcsCreateObservationInput>,
        page: Option<RcsCreateFirstPage>,
    ) -> RcsCreateAndClaimOutcome {
        self.client
            .create_and_claim_rcs_conversation(
                RcsCreateAndClaimRequest {
                    observation: observation(self.now),
                    expected_lifecycle_generation: self
                        .client
                        .rcs_link_lifecycle_generation()
                        .unwrap()
                        .unwrap(),
                    expected_link_generation: 4,
                    expected_session_generation: 7,
                    expected_context_revision: 1,
                    live_record: live,
                    first_page: page,
                },
                self.now,
            )
            .unwrap()
    }
}

fn observation(now: i64) -> RcsMappingObservation {
    let outgoing = NativeRcsOutgoing {
        outgoing_id: "google-outgoing".into(),
        sim_participant_id: "google-outgoing".into(),
        own_identity_raw: "+12025550100".into(),
        sim_payload: NativeRcsSimPayload {
            two: 2,
            sim_number: 7,
        },
        rcs_chats_enabled: true,
    };
    RcsMappingObservation {
        google_conversation_id: GOOGLE.into(),
        google_candidate_count: 1,
        participants: vec![RcsParticipantObservation {
            identity: PEER.into(),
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
            route_observed_at_ms: now,
            route_context_revision: 1,
            same_handset_evidence_id: "verified-handset".into(),
        },
        outgoing: outgoing.clone(),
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
            settings_observed_at_ms: now,
            settings_stream_epoch: 1,
            settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
            current_settings_sims: vec![outgoing],
            settings_validated_at_ms: now,
            conversation_observed_at_ms: now,
        },
        identity_region: "ZZ".into(),
        observed_at_ms: now,
        link_generation: 4,
        session_generation: 7,
        context_revision: 1,
        canonicalizer_revision: 1,
        mapping_revision: 1,
        link_state: RcsLinkState::Linked,
    }
}

fn record(id: &str, at: i64) -> RcsProjectedRecord {
    RcsProjectedRecord {
        google_message_id: id.into(),
        google_conversation_id: GOOGLE.into(),
        direction: Direction::Incoming,
        body: id.into(),
        sent_at_ms: Some(at),
        tmp_id: None,
        rcs_reported: false,
        e2ee_reported: None,
        alternate_message_ids: vec![],
        attachments: vec![],
    }
}

fn input(record: RcsProjectedRecord) -> RcsCreateObservationInput {
    RcsCreateObservationInput {
        record,
        reply_to_google_message_id: None,
        status: None,
    }
}

fn page(records: Vec<RcsProjectedRecord>, has_more: bool) -> RcsCreateFirstPage {
    let newest_ms = records.iter().filter_map(|r| r.sent_at_ms).max();
    RcsCreateFirstPage {
        records: records.into_iter().map(input).collect(),
        has_more,
        next_cursor: has_more.then(|| "cursor-page-2".into()),
        newest_ms,
    }
}

fn created(outcome: RcsCreateAndClaimOutcome) -> ConversationId {
    match outcome {
        RcsCreateAndClaimOutcome::Created {
            conversation_id, ..
        } => conversation_id,
        other => panic!("expected Created, got {other:?}"),
    }
}

#[test]
fn old_live_record_is_imported_and_seen() {
    let fixture = Fixture::new(now_ms() - 4 * DAY);
    let conversation =
        created(fixture.create(Some(record("old-live", fixture.now - WINDOW - 1)), None));
    let messages = fixture.client.messages(conversation).unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].payload.imported && messages[0].seen);
    assert_eq!(
        fixture.client.conversation_page(0, 10).unwrap().items[0].unread_count,
        0
    );
}

#[test]
fn same_timestamp_reply_waits_for_live_duplicate_parent() {
    let fixture = Fixture::new(now_ms() - DAY);
    let at = fixture.now - 1_000;
    let parent = record("z-parent", at);
    let mut first_page = page(vec![record("a-reply", at), parent.clone()], false);
    first_page.records[0].reply_to_google_message_id = Some("z-parent".into());
    let conversation = created(fixture.create(Some(parent), Some(first_page)));
    let messages = fixture.client.messages(conversation).unwrap();
    let parent = messages
        .iter()
        .find(|m| m.payload.body == "z-parent")
        .unwrap();
    let reply = messages
        .iter()
        .find(|m| m.payload.body == "a-reply")
        .unwrap();
    assert_eq!(
        reply.payload.reply_to,
        Some(parent.payload.record.message_id)
    );
}

#[test]
fn same_timestamp_reply_cycle_commits_both_messages() {
    let fixture = Fixture::new(now_ms() - DAY);
    let at = fixture.now - 1_000;
    let mut first_page = page(vec![record("a", at), record("b", at)], false);
    first_page.records[0].reply_to_google_message_id = Some("b".into());
    first_page.records[1].reply_to_google_message_id = Some("a".into());
    let conversation = created(fixture.create(None, Some(first_page)));
    assert_eq!(fixture.client.messages(conversation).unwrap().len(), 2);
}

#[test]
fn duplicate_live_status_does_not_downgrade_page_status() {
    let fixture = Fixture::new(now_ms() - DAY);
    let mut outgoing = record("outgoing", fixture.now - 1_000);
    outgoing.direction = Direction::Outgoing;
    let status = |status| RcsStatusApplication {
        google_message_id: "outgoing".into(),
        google_conversation_id: GOOGLE.into(),
        tmp_id: None,
        status,
    };
    let mut live = input(outgoing.clone());
    live.status = Some(status(RcsProjectedStatus::Sent));
    let mut first_page = page(vec![outgoing], false);
    first_page.records[0].status = Some(status(RcsProjectedStatus::Read));
    let conversation = created(fixture.create_inputs(Some(live), Some(first_page)));
    let message = &fixture.client.messages(conversation).unwrap()[0];
    let rank: i64 = sql(&fixture.config)
        .query_row(
            "SELECT status_rank FROM rcs_message_status WHERE message_id=?",
            [message.payload.record.message_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rank, 5);
}

#[test]
fn pure_rcs_replication_and_reply_routing() {
    let fixture = Fixture::new(now_ms() - 4 * DAY);
    let desktop_config = config(&fixture._dir, "desktop", &fixture.vault);
    let desktop = unlocked(&desktop_config, &fixture.vault);
    assert_eq!(
        fixture.resolve(fixture.now - 1_000),
        RcsBootstrapResolution::Create
    );
    let mut records: Vec<_> = (0..8)
        .map(|i| {
            let mut r = record(&format!("text-{i}"), fixture.now - (i + 1) * DAY * 45 / 100);
            if i % 2 == 1 {
                r.direction = Direction::Outgoing;
            }
            r
        })
        .collect();
    records[0].attachments.push(RcsIncomingAttachment {
        original_index: 0,
        media_type: "image/jpeg".into(),
        display_name: "photo.jpg".into(),
        plaintext_bytes: 100,
        too_large: false,
        media_ref: "photo-ref".into(),
    });
    let outcome = fixture.create(None, Some(page(records, false)));
    let RcsCreateAndClaimOutcome::Created {
        conversation_id,
        needs_more_recovery: false,
        media_receive_needed: true,
        outbox_enqueued: true,
        ..
    } = outcome
    else {
        panic!("{outcome:?}")
    };
    assert_eq!(fixture.client.messages(conversation_id).unwrap().len(), 8);
    let conn = sql(&fixture.config);
    let address: String = conn
        .query_row(
            "SELECT address FROM addresses WHERE conversation_id=?",
            [conversation_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(address, PEER);
    let counterpart: (i64, i64) = conn
        .query_row(
            "SELECT counterparts,has_group FROM conversation_counterparts WHERE conversation_id=?",
            [conversation_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counterpart, (1, 0));
    let mut server = Server::default();
    server.upload(&fixture.client);
    server.sync(&desktop);
    assert!(
        desktop
            .conversation_page(0, 10)
            .unwrap()
            .items
            .iter()
            .any(|v| v.conversation_id == conversation_id)
    );
    assert_eq!(desktop.messages(conversation_id).unwrap().len(), 8);
    assert_eq!(
        desktop
            .match_send_conversation(
                &[PEER.into()],
                &GatewayRoute::RcsLink {
                    gateway_device_id: fixture.config.device_id
                }
            )
            .unwrap(),
        Some(conversation_id)
    );
}

#[test]
fn floor_boundaries_cap_and_relink() {
    let linked = now_ms() - 4 * DAY;
    let fixture = Fixture::new(linked);
    let floor = linked - WINDOW;
    assert_eq!(fixture.resolve(floor), RcsBootstrapResolution::Dormant);
    assert_eq!(
        fixture.create(Some(record("floor", floor)), None),
        RcsCreateAndClaimOutcome::NoRecentMessages
    );
    assert_eq!(fixture.resolve(floor + 1), RcsBootstrapResolution::Create);
    created(fixture.create(Some(record("above", floor + 1)), None));
    let capped = Fixture::new(now_ms() - 45 * DAY);
    let before = counts(&capped.config);
    assert_eq!(
        capped.resolve(capped.now - 31 * DAY),
        RcsBootstrapResolution::Dormant
    );
    assert_eq!(
        capped.create(Some(record("old", capped.now - 31 * DAY)), None),
        RcsCreateAndClaimOutcome::NoRecentMessages
    );
    assert_eq!(counts(&capped.config), before);
    let relink = Fixture::new(now_ms() - 4 * DAY);
    relink
        .client
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            relink.now,
            relink.now,
        )
        .unwrap();
    relink
        .client
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Linked,
            true,
            true,
            true,
            relink.now + 1,
            relink.now + 1,
        )
        .unwrap();
    let relinked_since = meta(
        &relink.config,
        &format!("rcs_linked_since_v1/{}", relink.config.device_id),
    )
    .unwrap()
    .parse::<i64>()
    .unwrap();
    assert!(relinked_since >= relink.now);
    assert_eq!(
        relink.resolve(relink.now - DAY),
        RcsBootstrapResolution::Dormant
    );
    assert_eq!(
        relink.create(Some(record("pre-relink", relink.now - DAY)), None),
        RcsCreateAndClaimOutcome::NoRecentMessages
    );
}

#[test]
fn restore_guard_defers_without_writes() {
    let fixture = Fixture::new(now_ms() - DAY);
    set_meta(&fixture.config, "restore_guard", "1");
    let before = counts(&fixture.config);
    assert_eq!(
        fixture.resolve(fixture.now),
        RcsBootstrapResolution::Deferred
    );
    assert_eq!(
        fixture.create(Some(record("recent", fixture.now)), None),
        RcsCreateAndClaimOutcome::NotReady
    );
    assert_eq!(counts(&fixture.config), before);
}

#[test]
fn later_invalid_record_rolls_back_everything() {
    let fixture = Fixture::new(now_ms() - DAY);
    let tables = [
        "messages",
        "addresses",
        "rcs_conversation_mappings",
        "rcs_lane_ownership",
        "outbox",
    ];
    let before: Vec<_> = tables
        .iter()
        .map(|table| rows(&fixture.config, table))
        .collect();
    let context = meta(&fixture.config, "rcs_mapping_context_v1");
    let route = meta(&fixture.config, "rcs_accepted_carrier_route_v1");
    let mut invalid = record("invalid", fixture.now - 1_000);
    invalid.body = "x".repeat(16_385);
    assert_eq!(
        fixture.create(
            None,
            Some(page(
                vec![record("valid", fixture.now - 2_000), invalid],
                false
            ))
        ),
        RcsCreateAndClaimOutcome::Refused {
            code: "ingest_rejected"
        }
    );
    for (table, expected) in tables.iter().zip(before) {
        assert_eq!(rows(&fixture.config, table), expected, "{table}");
    }
    assert_eq!(meta(&fixture.config, "rcs_mapping_context_v1"), context);
    assert_eq!(
        meta(&fixture.config, "rcs_accepted_carrier_route_v1"),
        route
    );
}

#[test]
fn incomplete_first_page_persists_resume_cursor() {
    let fixture = Fixture::new(now_ms() - DAY);
    let outcome = fixture.create(
        None,
        Some(page(vec![record("first", fixture.now - 1_000)], true)),
    );
    let RcsCreateAndClaimOutcome::Created {
        conversation_id,
        needs_more_recovery: true,
        ..
    } = outcome
    else {
        panic!("{outcome:?}")
    };
    let recovery: serde_json::Value = serde_json::from_str(
        &meta(&fixture.config, &format!("rcs_recovery:{conversation_id}")).unwrap(),
    )
    .unwrap();
    assert_eq!(recovery["incomplete"], true);
    assert_eq!(recovery["resume_hint"]["cursor"], "cursor-page-2");
}

#[test]
fn live_and_history_preserve_provenance_and_duplicate_sweeps_are_quiet() {
    let fixture = Fixture::new(now_ms() - DAY);
    let live = record("live", fixture.now - 1_000);
    let history = record("history", fixture.now - 2_000);
    let conversation =
        created(fixture.create(Some(live.clone()), Some(page(vec![history.clone()], false))));
    let messages = fixture.client.messages(conversation).unwrap();
    let live_message = messages.iter().find(|m| m.payload.body == "live").unwrap();
    let old_message = messages
        .iter()
        .find(|m| m.payload.body == "history")
        .unwrap();
    assert!(!live_message.payload.imported && !live_message.seen);
    assert!(old_message.payload.imported && old_message.seen);
    assert_eq!(
        fixture.client.conversation_page(0, 10).unwrap().items[0].unread_count,
        1
    );
    let desktop_config = config(&fixture._dir, "desktop", &fixture.vault);
    let desktop = unlocked(&desktop_config, &fixture.vault);
    let mut server = Server::default();
    server.upload(&fixture.client);
    server.sync(&desktop);
    let banners: i64 = sql(&desktop_config)
        .query_row("SELECT COUNT(*) FROM banner_candidates", [], |r| r.get(0))
        .unwrap();
    assert!(banners > 0);
    let before = counts(&fixture.config);
    for record in [live, history] {
        assert_eq!(
            fixture
                .client
                .ingest_rcs_receive_observation_replying_with_progress(
                    conversation,
                    1,
                    record,
                    None,
                    RcsObservationProvenance::Historical,
                    None
                )
                .unwrap(),
            (RcsReceiveOutcome::Duplicate, false)
        );
    }
    assert_eq!(counts(&fixture.config), before);
}
