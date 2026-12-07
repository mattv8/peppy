//! Phone rules on the gateway's send path: `refuseSend` and `holdSend` rules remove a command
//! from every listing and from carrier admission, settlement retires refused commands, and the
//! rule set's scope (switches, limits, transport, offset) decides when a rule applies.
//!
//! Hold windows are built from the wall clock because the listings read it; each test computes
//! its window from the current UTC minute so the result does not depend on when it runs.
mod common;

use common::*;
use peppy_client_core::{AutomaticPermitDecision, PermitBlock, PermitDecision, SendState};
use peppy_client_core::{ConversationId, SendCancellationState};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;
use tempfile::TempDir;

const PLUGIN: &str = "dev.peppy.rules";
const NAME: &str = "Rules";
const MINUTES_PER_DAY: u64 = 1_440;

struct Fixture {
    _dir: TempDir,
    vault: Vault,
    gateway_cfg: ClientConfig,
    desktop_cfg: ClientConfig,
    gateway: Client,
    desktop: Client,
    server: Server,
}

struct Queued {
    conversation: ConversationId,
    command: CommandId,
    message: MessageId,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// The UTC minute of day `offset_minutes` after `now`.
fn minute_at(now: i64, offset_minutes: i64) -> u64 {
    let minutes = now / 60_000 + offset_minutes;
    minutes.rem_euclid(MINUTES_PER_DAY as i64) as u64
}

/// A window of twenty minutes centred on `minute`; it may wrap midnight.
fn window_around(minute: u64) -> (u64, u64) {
    (
        (minute + MINUTES_PER_DAY - 10) % MINUTES_PER_DAY,
        (minute + 10) % MINUTES_PER_DAY,
    )
}

fn raw(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();
    connection
}

fn attempt_count(path: &Path, command: CommandId) -> i64 {
    raw(path)
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

fn rule_set_rows(path: &Path, writer: DeviceId) -> i64 {
    raw(path)
        .query_row(
            "SELECT COUNT(*) FROM phone_rule_sets WHERE writer_device_id=?",
            [writer.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

fn refuse(id: &str, condition: Value) -> Value {
    json!({"rules": [{
        "id": id,
        "trigger": "sendDispatch",
        "conditions": [condition],
        "actions": ["refuseSend", "recordMatch"]
    }]})
}

fn refuse_address(id: &str) -> Value {
    refuse(id, json!({"type": "address", "anyOf": [ADDRESS]}))
}

fn hold_window(id: &str, start: u64, end: u64) -> Value {
    json!({"rules": [{
        "id": id,
        "trigger": "sendDispatch",
        "conditions": [{"type": "timeWindow", "startMinute": start, "endMinute": end, "weekdays": []}],
        "actions": ["holdSend"]
    }]})
}

fn parsed(value: Value) -> peppy_phone_rules::RuleSet {
    serde_json::from_value(value).unwrap()
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let desktop_cfg = config(&dir, "desktop", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let mut server = Server::default();
    assert!(gateway.publish_phone_rules_capability(now_ms()).unwrap());
    server.upload(&gateway);
    server.sync(&desktop);
    Fixture {
        _dir: dir,
        vault,
        gateway_cfg,
        desktop_cfg,
        gateway,
        desktop,
        server,
    }
}

/// Writes the desktop's rule set for the fixture's gateway and delivers it to the gateway.
fn write_rules(f: &mut Fixture, rules: Value, at_ms: i64) {
    f.desktop
        .set_phone_rule_set(f.gateway_cfg.device_id, PLUGIN, NAME, &parsed(rules), at_ms)
        .unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);
}

fn queue(f: &mut Fixture, body: &str) -> Queued {
    let conversation = ConversationId::new();
    let queued = f
        .desktop
        .queue_send(sms(conversation, body), route(&f.gateway_cfg))
        .unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);
    Queued {
        conversation,
        command: queued.command_id,
        message: queued.message_id,
    }
}

fn listed(gateway: &Client, command: CommandId) -> bool {
    gateway
        .pending_commands()
        .unwrap()
        .iter()
        .any(|item| item.command_id == command)
}

fn automatic_listed(gateway: &Client, command: CommandId) -> bool {
    gateway
        .pending_automatic_commands()
        .unwrap()
        .iter()
        .any(|item| item.command_id == command)
}

fn assert_held_by_rule(gateway: &Client, command: CommandId) {
    assert!(matches!(
        gateway.begin_send_attempt_at(command, now_ms()).unwrap(),
        PermitDecision::Blocked(PermitBlock::RuleHeld)
    ));
}

#[test]
fn no_rule_set_leaves_listing_and_admission_unchanged() {
    let mut f = fixture();
    let queued = queue(&mut f, "plain");
    assert!(listed(&f.gateway, queued.command));
    assert!(automatic_listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn refuse_rule_removes_the_command_then_settlement_retires_it_as_never_sent() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "refused text");
    assert!(!listed(&f.gateway, queued.command));
    assert!(!automatic_listed(&f.gateway, queued.command));
    assert_held_by_rule(&f.gateway, queued.command);
    assert_eq!(
        attempt_count(&f.gateway_cfg.database_path, queued.command),
        0
    );

    let first = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(first.sends_refused, 1);
    assert!(first.progressed);
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    let message = only_message(&f.desktop, queued.conversation);
    assert_eq!(message.send_state, Some(SendState::FailedBeforeSubmission));
    assert_eq!(message.send_refusal, None);

    assert!(
        raw(&f.gateway_cfg.database_path)
            .query_row(
                "SELECT retired FROM command_ledger WHERE command_id=?",
                [queued.command.to_string()],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    );
    let second = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(second.sends_refused, 0);
    assert!(!listed(&f.gateway, queued.command));
    assert_held_by_rule(&f.gateway, queued.command);
    assert_eq!(
        attempt_count(&f.gateway_cfg.database_path, queued.command),
        0
    );
}

#[test]
fn hold_rule_leaves_the_ledger_untouched_and_counts_once() {
    let mut f = fixture();
    let (start, end) = window_around(minute_at(now_ms(), 0));
    write_rules(&mut f, hold_window("hold-now", start, end), now_ms());
    f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    let queued = queue(&mut f, "held text");
    assert!(!listed(&f.gateway, queued.command));
    assert_held_by_rule(&f.gateway, queued.command);

    assert_eq!(
        f.gateway.run_phone_rules(now_ms(), 0).unwrap().sends_held,
        1
    );
    assert_eq!(
        f.gateway.run_phone_rules(now_ms(), 0).unwrap().sends_held,
        0
    );
    assert!(!listed(&f.gateway, queued.command));
    assert_eq!(
        attempt_count(&f.gateway_cfg.database_path, queued.command),
        0
    );
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms() + 3 * 60 * 60_000)
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn hold_never_applies_before_the_utc_offset_is_known() {
    let mut f = fixture();
    let (start, end) = window_around(minute_at(now_ms(), 0));
    write_rules(&mut f, hold_window("hold-now", start, end), now_ms());
    let queued = queue(&mut f, "no offset yet");
    assert!(listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn utc_offset_moves_the_hold_window() {
    let mut f = fixture();
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 120));
    write_rules(&mut f, hold_window("hold-shifted", start, end), now);
    let queued = queue(&mut f, "shifted");

    f.gateway.run_phone_rules(now, 120).unwrap();
    assert!(!listed(&f.gateway, queued.command));
    f.gateway.run_phone_rules(now, 0).unwrap();
    assert!(listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now)
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn refuse_wins_over_hold_when_both_match() {
    let mut f = fixture();
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    write_rules(
        &mut f,
        json!({"rules": [
            hold_window("hold-now", start, end)["rules"][0].clone(),
            refuse_address("refuse-known")["rules"][0].clone()
        ]}),
        now,
    );
    let queued = queue(&mut f, "both");
    let report = f.gateway.run_phone_rules(now, 0).unwrap();
    assert_eq!(report.sends_refused, 1);
    assert_eq!(report.sends_held, 0);
    assert_held_by_rule(&f.gateway, queued.command);
}

#[test]
fn a_command_with_an_attempt_row_is_not_fenced_by_a_later_rule() {
    let mut f = fixture();
    let queued = queue(&mut f, "already attempted");
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        0
    );
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::AlreadyAttempted(_)
    ));
}

#[test]
fn send_cancellation_still_confirms_for_a_held_command() {
    let mut f = fixture();
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    write_rules(&mut f, hold_window("hold-now", start, end), now);
    f.gateway.run_phone_rules(now, 0).unwrap();
    let queued = queue(&mut f, "cancel while held");
    assert_held_by_rule(&f.gateway, queued.command);

    f.gateway
        .publish_send_cancellation_capability(true)
        .unwrap();
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    f.desktop.request_send_cancellation(queued.message).unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);
    assert!(f.gateway.process_pending_send_cancellations().unwrap());
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    assert_eq!(
        f.desktop
            .message_send_cancellation(queued.message)
            .unwrap()
            .state,
        SendCancellationState::Confirmed
    );
}

#[test]
fn automatic_listing_omits_a_fenced_command_and_admission_blocks_it() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "automatic");
    assert!(!automatic_listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_automatic_send_attempt(queued.command, None, now_ms())
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::RuleHeld)
    ));
}

#[test]
fn master_entry_and_withdrawal_switches_end_the_gate() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "switched");
    assert!(!listed(&f.gateway, queued.command));

    f.gateway.set_phone_rules_master_enabled(false).unwrap();
    assert!(listed(&f.gateway, queued.command));
    f.gateway.set_phone_rules_master_enabled(true).unwrap();
    assert!(!listed(&f.gateway, queued.command));

    f.gateway
        .set_phone_rule_entry_enabled(PLUGIN, f.desktop_cfg.device_id, false)
        .unwrap();
    assert!(listed(&f.gateway, queued.command));
    f.gateway
        .set_phone_rule_entry_enabled(PLUGIN, f.desktop_cfg.device_id, true)
        .unwrap();
    assert!(!listed(&f.gateway, queued.command));

    assert!(
        f.desktop
            .withdraw_phone_rule_set(f.gateway_cfg.device_id, PLUGIN, now_ms())
            .unwrap()
    );
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);
    assert!(listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn a_newer_revision_of_a_switched_off_entry_stays_off() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    f.gateway
        .set_phone_rule_entry_enabled(PLUGIN, f.desktop_cfg.device_id, false)
        .unwrap();
    write_rules(&mut f, refuse_address("refuse-other"), now_ms() + 10);
    let queued = queue(&mut f, "still off");
    assert!(listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn retiring_a_revoked_producer_drops_its_rule_sets() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    assert_eq!(
        rule_set_rows(&f.gateway_cfg.database_path, f.desktop_cfg.device_id),
        1
    );
    f.gateway
        .retire_unattempted_commands_from_producers(&[f.desktop_cfg.device_id])
        .unwrap();
    assert_eq!(
        rule_set_rows(&f.gateway_cfg.database_path, f.desktop_cfg.device_id),
        0
    );
}

#[test]
fn transport_condition_refuses_mms_and_lets_sms_through() {
    let mut f = fixture();
    write_rules(
        &mut f,
        refuse("refuse-mms", json!({"type": "transport", "anyOf": ["mms"]})),
        now_ms(),
    );
    let sms_command = queue(&mut f, "an sms").command;
    let mms = f
        .desktop
        .queue_mms(
            OutgoingMms {
                conversation_id: ConversationId::new(),
                recipients: vec![ADDRESS.into()],
                body: "an mms".into(),
                attachment_ids: Vec::new(),
                subject: None,
            },
            route(&f.gateway_cfg),
        )
        .unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);

    assert!(listed(&f.gateway, sms_command));
    assert!(!listed(&f.gateway, mms.command_id));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(sms_command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
    assert_held_by_rule(&f.gateway, mms.command_id);
}

/// A linked RCS mapping on the gateway, observed as the RCS send tests observe it.
fn rcs_observation(participant: &str) -> RcsMappingObservation {
    RcsMappingObservation {
        google_conversation_id: "conversation-local".into(),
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
                link_generation: 1,
                session_generation: 1,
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
        identity_region: "US".into(),
        observed_at_ms: 1_000,
        context_revision: 1,
        link_generation: 1,
        session_generation: 1,
        canonicalizer_revision: 1,
        mapping_revision: 1,
        link_state: RcsLinkState::Linked,
    }
}

struct RcsFixture {
    _dir: TempDir,
    sender: Client,
    gateway: Client,
    gateway_id: DeviceId,
    path: std::path::PathBuf,
    conversation: ConversationId,
    command: CommandId,
    observation: RcsMappingObservation,
    server: Server,
}

/// One RCS-link command on a linked gateway, queued by a sender and delivered to the gateway.
fn rcs_fixture(recipient: &str) -> RcsFixture {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let sender_config = config(&dir, "sender-rcs", &vault);
    let gateway_config = config(&dir, "gateway-rcs", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    let captured = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: recipient.into(),
            body: String::new(),
            provider_message_id: Some("provider-rcs-local".into()),
            imported: true,
        })
        .unwrap();
    let observation = rcs_observation(recipient);
    assert!(matches!(
        gateway.verify_rcs_mapping(&observation, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let queued = sender
        .queue_send(
            OutgoingSms {
                conversation_id: captured.conversation_id,
                recipients: vec![recipient.into()],
                body: "held rcs text".into(),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: gateway_config.device_id,
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    RcsFixture {
        path: gateway_config.database_path.clone(),
        gateway_id: gateway_config.device_id,
        _dir: dir,
        sender,
        gateway,
        conversation: captured.conversation_id,
        command: queued.command_id,
        observation,
        server,
    }
}

#[test]
fn rcs_admission_sites_refuse_a_held_command_and_the_native_listing_omits_it() {
    let f = rcs_fixture("+12025550123");
    let command = f.command;
    let listed_before = |gateway: &Client| {
        gateway
            .pending_native_rcs_commands()
            .unwrap()
            .iter()
            .any(|item| item.command_id == command)
    };
    assert!(listed_before(&f.gateway));
    let preparation = f.gateway.prepare_native_rcs_send(command, 1_000).unwrap();

    assert!(f.gateway.publish_phone_rules_capability(now_ms()).unwrap());
    let rules = serde_json::from_value(json!({"rules": [{
        "id": "refuse-peer",
        "trigger": "sendDispatch",
        "conditions": [{"type": "address", "anyOf": ["+12025550123"]}],
        "actions": ["refuseSend"]
    }]}))
    .unwrap();
    f.gateway
        .set_phone_rule_set(f.gateway_id, PLUGIN, NAME, &rules, now_ms())
        .unwrap();

    assert!(!listed_before(&f.gateway));
    assert!(matches!(
        f.gateway.prepare_native_rcs_send(command, 1_000),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert!(matches!(
        f.gateway
            .begin_native_rcs_send(preparation, &f.observation, 1_000),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert!(matches!(
        f.gateway
            .begin_rcs_send_attempt(command, &f.observation, 1_000),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert_eq!(attempt_count(&f.path, command), 0);
}

const RCS_PEER: &str = "+12025550123";
const CARRIER_PEER: &str = "+12025550199";

fn refuse_body(id: &str, phrase: &str) -> Value {
    refuse(id, json!({"type": "bodyContains", "anyOf": [phrase]}))
}

/// Publishes the gateway's own rule set for its RCS fixture, as the RCS send tests do.
fn rcs_rules(f: &RcsFixture, rules: Value) {
    assert!(f.gateway.publish_phone_rules_capability(now_ms()).unwrap());
    f.gateway
        .set_phone_rule_set(f.gateway_id, PLUGIN, NAME, &parsed(rules), now_ms())
        .unwrap();
}

fn queue_rcs_text(f: &RcsFixture, body: &str) -> CommandId {
    let queued = f
        .sender
        .queue_send(
            OutgoingSms {
                conversation_id: f.conversation,
                recipients: vec![RCS_PEER.into()],
                body: body.into(),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: f.gateway_id,
            },
        )
        .unwrap();
    queued.command_id
}

fn native_listed(gateway: &Client, command: CommandId) -> bool {
    gateway
        .pending_native_rcs_commands()
        .unwrap()
        .iter()
        .any(|item| item.command_id == command)
}

#[test]
fn held_native_text_page_does_not_hide_a_later_eligible_command() {
    let mut f = rcs_fixture(RCS_PEER);
    rcs_rules(&f, refuse_body("refuse-held", "held block"));
    for n in 0..100 {
        queue_rcs_text(&f, &format!("held block {n}"));
    }
    let plain = queue_rcs_text(&f, "plain after the page");
    while f.server.upload(&f.sender) > 0 {}
    // One sync applies one batch of journal rows; the second call applies the rest of the 101.
    f.server.sync(&f.gateway);
    f.server.sync(&f.gateway);

    assert!(native_listed(&f.gateway, plain));
    assert!(native_listed(&f.gateway, f.command));
}

#[test]
fn held_carrier_candidate_does_not_take_its_conversation_slot() {
    let mut f = rcs_fixture(RCS_PEER);
    rcs_rules(&f, refuse_body("refuse-held-carrier", "held carrier"));
    let conversation = f
        .gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: CARRIER_PEER.into(),
            body: String::new(),
            provider_message_id: Some("provider-carrier-slot".into()),
            imported: true,
        })
        .unwrap()
        .conversation_id;
    let route = GatewayRoute::Carrier {
        gateway_device_id: f.gateway_id,
        subscription_id: "android-subscription-7".into(),
    };
    let queue = |body: &str| {
        f.sender
            .queue_send(
                OutgoingSms {
                    conversation_id: conversation,
                    recipients: vec![CARRIER_PEER.into()],
                    body: body.into(),
                },
                route.clone(),
            )
            .unwrap()
            .command_id
    };
    let held = queue("held carrier");
    let plain = queue("plain carrier");
    f.server.upload(&f.sender);
    f.server.sync(&f.gateway);

    assert!(!native_listed(&f.gateway, held));
    assert!(native_listed(&f.gateway, plain));
}

#[test]
fn held_command_is_absent_from_the_native_and_media_listings_without_rows() {
    let mut f = rcs_fixture(RCS_PEER);
    rcs_rules(&f, refuse_body("refuse-held-media", "held picture"));
    let command = queue_rcs_text(&f, "held picture");
    f.server.upload(&f.sender);
    f.server.sync(&f.gateway);

    assert!(!native_listed(&f.gateway, command));
    let media = f
        .gateway
        .pending_rcs_media_commands(now_ms())
        .unwrap()
        .iter()
        .any(|item| item.command_id == command);
    assert!(!media);
    assert_eq!(
        raw(&f.path)
            .query_row(
                "SELECT COUNT(*) FROM rcs_media_send_ledger WHERE command_id=?",
                [command.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
}

#[test]
fn refusal_after_a_confirmed_cancellation_reports_nothing_new() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "cancelled before settlement");
    f.gateway
        .publish_send_cancellation_capability(true)
        .unwrap();
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    f.desktop.request_send_cancellation(queued.message).unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);
    assert!(f.gateway.process_pending_send_cancellations().unwrap());

    let settled = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(settled.sends_refused, 0);
    assert!(
        !raw(&f.gateway_cfg.database_path)
            .query_row(
                "SELECT retired FROM command_ledger WHERE command_id=?",
                [queued.command.to_string()],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    );
}

#[test]
fn a_group_refusal_already_recorded_is_not_reported_again() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "already refused by the group");
    raw(&f.gateway_cfg.database_path)
        .execute(
            "INSERT INTO metadata(k,v) VALUES(?,?)",
            params![
                format!("rcs_group_send_reason_v1/{}", queued.command),
                "\"members_changed\""
            ],
        )
        .unwrap();

    let report = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(report.sends_refused, 0);
}

#[test]
fn a_begun_group_create_defers_refusal_settlement_until_its_outcome() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "group create outstanding");
    let begun = raw(&f.gateway_cfg.database_path);
    begun
        .execute(
            "INSERT INTO rcs_group_create_ledger(conversation_id,command_id,state,attempted_at_ms) VALUES(?,?,'begun',0)",
            params![queued.conversation.to_string(), queued.command.to_string()],
        )
        .unwrap();

    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        0
    );
    begun
        .execute(
            "DELETE FROM rcs_group_create_ledger WHERE command_id=?",
            [queued.command.to_string()],
        )
        .unwrap();
    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        1
    );
}

#[test]
fn a_retired_command_writes_nothing_and_stays_out_after_its_rule_is_withdrawn() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let queued = queue(&mut f, "refused then withdrawn");
    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        1
    );
    f.desktop
        .withdraw_phone_rule_set(f.gateway_cfg.device_id, PLUGIN, now_ms())
        .unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);

    let outbox_before = f.gateway.pending_outbox_count().unwrap();
    assert!(!listed(&f.gateway, queued.command));
    assert!(!automatic_listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Blocked(PermitBlock::NotReceived)
    ));
    assert!(matches!(
        f.gateway
            .begin_automatic_send_attempt(queued.command, None, now_ms())
            .unwrap(),
        AutomaticPermitDecision::Blocked(_)
    ));
    assert_eq!(f.gateway.pending_outbox_count().unwrap(), outbox_before);
    assert_eq!(
        attempt_count(&f.gateway_cfg.database_path, queued.command),
        0
    );
}

#[test]
fn a_held_command_relists_when_the_switch_is_off_or_the_rule_is_withdrawn() {
    let mut f = fixture();
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    write_rules(&mut f, hold_window("hold-now", start, end), now);
    f.gateway.run_phone_rules(now, 0).unwrap();
    let queued = queue(&mut f, "held until switched off");
    assert!(!listed(&f.gateway, queued.command));

    f.gateway.set_phone_rules_master_enabled(false).unwrap();
    assert!(listed(&f.gateway, queued.command));
    f.gateway.set_phone_rules_master_enabled(true).unwrap();
    assert!(!listed(&f.gateway, queued.command));

    f.desktop
        .withdraw_phone_rule_set(f.gateway_cfg.device_id, PLUGIN, now_ms())
        .unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);
    assert!(listed(&f.gateway, queued.command));
    assert!(matches!(
        f.gateway
            .begin_send_attempt_at(queued.command, now_ms())
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn fence_any_reports_held_work_only_while_a_rule_holds_one() {
    let mut f = fixture();
    assert!(!f.gateway.phone_rules_fence_any(now_ms()).unwrap());
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    write_rules(&mut f, hold_window("hold-now", start, end), now);
    f.gateway.run_phone_rules(now, 0).unwrap();
    queue(&mut f, "held for the fence");
    assert!(f.gateway.phone_rules_fence_any(now_ms()).unwrap());

    f.gateway.set_phone_rules_master_enabled(false).unwrap();
    assert!(!f.gateway.phone_rules_fence_any(now_ms()).unwrap());
}

#[test]
fn retiring_a_writer_removes_this_gateways_switch_even_when_another_gateway_holds_its_rules() {
    let mut f = fixture();
    let other_config = config(&f._dir, "other-gateway", &f.vault);
    let other = unlocked(&other_config, &f.vault);
    other.publish_phone_rules_capability(now_ms()).unwrap();
    f.server.upload(&other);
    f.server.sync(&f.desktop);
    f.desktop
        .set_phone_rule_set(
            other_config.device_id,
            PLUGIN,
            NAME,
            &parsed(refuse_address("refuse-other")),
            now_ms(),
        )
        .unwrap();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    f.gateway
        .set_phone_rule_entry_enabled(PLUGIN, f.desktop_cfg.device_id, false)
        .unwrap();
    assert_eq!(local_rows(&f.gateway_cfg.database_path), 1);

    f.gateway
        .retire_unattempted_commands_from_producers(&[f.desktop_cfg.device_id])
        .unwrap();
    assert_eq!(local_rows(&f.gateway_cfg.database_path), 0);
}

fn local_rows(path: &Path) -> i64 {
    raw(path)
        .query_row(
            "SELECT COUNT(*) FROM phone_rule_local WHERE plugin_id=?",
            [PLUGIN],
            |row| row.get(0),
        )
        .unwrap()
}

/// A picture for the fixture's mapped chat, carried by MMS and delivered to the gateway.
fn queue_picture(f: &mut RcsFixture) -> CommandId {
    let source = f._dir.path().join("held-picture.txt");
    std::fs::write(&source, b"picture").unwrap();
    let attachment = f
        .sender
        .prepare_attachment(&source, "text/plain", "picture.txt")
        .unwrap();
    let command = f
        .sender
        .queue_mms(
            OutgoingMms {
                conversation_id: f.conversation,
                recipients: vec![RCS_PEER.into()],
                body: "held picture".into(),
                attachment_ids: vec![attachment.attachment_id],
                subject: None,
            },
            GatewayRoute::Carrier {
                gateway_device_id: f.gateway_id,
                subscription_id: "android-subscription-7".into(),
            },
        )
        .unwrap()
        .command_id;
    f.sender
        .mark_attachment_uploaded(attachment.attachment_id, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    f.server.upload(&f.sender);
    f.server.sync(&f.gateway);
    let download = f._dir.path().join("held-picture-download");
    std::fs::copy(
        f.sender
            .native_cipher_file(attachment.attachment_id)
            .unwrap(),
        &download,
    )
    .unwrap();
    f.gateway
        .install_downloaded_attachment(attachment.attachment_id, &download)
        .unwrap();
    command
}

fn media_state(path: &Path, command: CommandId) -> String {
    raw(path)
        .query_row(
            "SELECT state FROM rcs_media_send_ledger WHERE command_id=? ORDER BY attachment_index LIMIT 1",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

/// With a rule that holds or refuses the picture, the picture's ledger row stays `pending`: no
/// upload is offered, none is authorized, and the prepared-send path refuses it.
fn assert_held_picture_gets_no_upload(rules: Value, hold: bool) {
    let mut f = rcs_fixture(RCS_PEER);
    let command = queue_picture(&mut f);
    assert!(
        f.gateway
            .pending_rcs_media_commands(now_ms())
            .unwrap()
            .iter()
            .any(|item| item.command_id == command)
    );
    assert_eq!(media_state(&f.path, command), "pending");

    rcs_rules(&f, rules);
    if hold {
        f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    }
    assert!(
        !f.gateway
            .pending_rcs_media_commands(now_ms())
            .unwrap()
            .iter()
            .any(|item| item.command_id == command)
    );
    assert!(
        f.gateway
            .next_rcs_media_attachment(command, now_ms())
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        f.gateway.mark_rcs_media_uploading(command, 0),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert!(matches!(
        f.gateway
            .prepare_native_rcs_media_send(command, 0, now_ms()),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert_eq!(media_state(&f.path, command), "pending");
}

#[test]
fn a_refused_picture_is_never_authorized_for_upload() {
    assert_held_picture_gets_no_upload(
        json!({"rules": [{
            "id": "refuse-picture",
            "trigger": "sendDispatch",
            "conditions": [{"type": "address", "anyOf": [RCS_PEER]}],
            "actions": ["refuseSend"]
        }]}),
        false,
    );
}

#[test]
fn a_held_picture_is_never_authorized_for_upload() {
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    assert_held_picture_gets_no_upload(
        json!({"rules": [{
            "id": "hold-picture",
            "trigger": "sendDispatch",
            "conditions": [{"type": "timeWindow", "startMinute": start, "endMinute": end, "weekdays": []}],
            "actions": ["holdSend"]
        }]}),
        true,
    );
}

#[test]
fn settlement_continues_past_one_batch_of_refusals() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let refused: Vec<CommandId> = (0..55)
        .map(|n| queue(&mut f, &format!("refused {n}")).command)
        .collect();

    let first = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(first.sends_refused, 50);
    assert!(first.more);
    let second = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(second.sends_refused, 5);
    assert!(!second.more);
    for command in refused {
        assert!(
            raw(&f.gateway_cfg.database_path)
                .query_row(
                    "SELECT retired FROM command_ledger WHERE command_id=?",
                    [command.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
        );
    }
}

#[test]
fn a_full_page_of_unchanged_held_commands_reports_more_but_no_progress() {
    let mut f = fixture();
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    write_rules(&mut f, hold_window("hold-now", start, end), now);
    f.gateway.run_phone_rules(now, 0).unwrap();
    for n in 0..100 {
        queue(&mut f, &format!("held {n}"));
    }

    let first = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(first.sends_held, 50);
    let second = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(second.sends_held, 50);
    let wrapped = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(wrapped.sends_held, 0);
    assert!(!wrapped.more);

    let unchanged = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(unchanged.sends_held, 0);
    assert!(unchanged.more);
    assert!(!unchanged.progressed);
}

const SUBSCRIPTION: &str = "android-subscription-7";
const GOOGLE: &str = "g-weekend";
const SELF: &str = "+14155550100";
const GROUP_ALEX: &str = "+14155552671";
const GROUP_SAM: &str = "+14155552672";

/// Google's group participant, as the group create and route tests build it.
fn group_participant(number: &str, is_self: bool) -> Value {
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

fn group_digest(members: &[&str]) -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let mut sorted = members.to_vec();
    sorted.sort_unstable();
    STANDARD.encode(Sha256::digest(sorted.join("\n").as_bytes()))
}

fn group_snapshot(members: &[&str], at: i64) -> String {
    let mut participants = vec![group_participant(SELF, true)];
    participants.extend(
        members
            .iter()
            .map(|number| group_participant(number, false)),
    );
    json!({
        "code": "conversation_candidate_snapshot",
        "snapshot_token": "1:2:1",
        "generation": 1,
        "stream_epoch": 2,
        "revision": 1,
        "run_incarnation": "run",
        "pairing_evidence_id": "pairing",
        "complete": true,
        "conversations": [{
            "google_conversation_id": GOOGLE,
            "conversation_type": 2,
            "conversation_status": 1,
            "classification": "eligible",
            "group": true,
            "visible_non_self_count": members.len(),
            "last_message_ms": at,
            "participants": participants,
            "name": "Weekend",
            "is_group_chat": true,
            "read_only": false,
            "invisible_participant_count": 0,
            "member_digest": group_digest(members),
        }],
    })
    .to_string()
}

/// A live group link: a linked lifecycle, a contact book and a mapping for the group members.
fn live_group_fixture() -> RcsFixture {
    let f = rcs_fixture(GROUP_ALEX);
    let now = now_ms();
    f.gateway
        .capture_contact_book(
            &json!({
                "schema_version": 1,
                "book": {"id": "group-region", "owner_device_id": f.gateway_id.to_string(),
                    "generation": "1", "state": "active", "region": "US"},
                "contacts": []
            })
            .to_string(),
        )
        .unwrap();
    f.gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    f.gateway
        .ingest_group_candidates(&group_snapshot(&[GROUP_ALEX, GROUP_SAM], now), now)
        .unwrap();
    f
}

/// Queues a group text to the gateway over carrier MMS, as the desktop does, and delivers it.
fn queue_group_text(f: &mut RcsFixture, members: &[&str]) -> (ConversationId, CommandId) {
    let draft = f
        .sender
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "group text".into(),
            recipients: members.iter().map(|m| (*m).to_owned()).collect(),
            attachment_ids: Vec::new(),
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: f.gateway_id,
                subscription_id: SUBSCRIPTION.into(),
            }),
        })
        .unwrap();
    let queued = f
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: Some("Weekend".into()),
                expected_member_revision: None,
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap();
    while f.server.upload(&f.sender) > 0 {}
    f.server.sync(&f.gateway);
    f.server.sync(&f.gateway);
    (draft.conversation_id, queued.command_id)
}

fn outbox(f: &RcsFixture) -> usize {
    f.gateway.pending_outbox_count().unwrap()
}

fn group_create_rows(path: &Path, command: CommandId) -> i64 {
    raw(path)
        .query_row(
            "SELECT (SELECT COUNT(*) FROM rcs_group_create_ledger WHERE command_id=?1)+(SELECT COUNT(*) FROM rcs_group_create_permits WHERE command_id=?1)",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_held_group_create_permit_is_refused_and_writes_no_create_rows() {
    let mut f = live_group_fixture();
    let (conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    let rules = json!({"rules": [{
        "id": "refuse-group-member",
        "trigger": "sendDispatch",
        "conditions": [{"type": "address", "anyOf": [GROUP_ALEX]}],
        "actions": ["refuseSend"]
    }]});
    rcs_rules(&f, rules);
    let before_outbox = outbox(&f);
    let before_rows = group_create_rows(&f.path, command);

    assert!(matches!(
        f.gateway
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert_eq!(group_create_rows(&f.path, command), before_rows);
    assert_eq!(outbox(&f), before_outbox);
}

#[test]
fn a_held_group_command_writes_nothing_when_probed_for_carrier_route() {
    let mut f = live_group_fixture();
    let (conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    let permit = f
        .gateway
        .begin_rcs_group_create(conversation, command, now_ms())
        .unwrap();
    assert!(matches!(permit, GroupCreateBegin::Permit(_)));
    f.gateway
        .commit_rcs_group_create(command, r#"{"code":"not_rcs"}"#)
        .unwrap();
    let probe_at = now_ms() + 31_000;
    let listed = f
        .gateway
        .pending_group_carrier_route_at(SUBSCRIPTION, probe_at)
        .unwrap();
    assert!(
        listed
            .probes
            .iter()
            .any(|probe| probe.command_id == command)
    );

    rcs_rules(
        &f,
        json!({"rules": [{
            "id": "refuse-group-member",
            "trigger": "sendDispatch",
            "conditions": [{"type": "address", "anyOf": [GROUP_ALEX]}],
            "actions": ["refuseSend"]
        }]}),
    );
    let before_outbox = outbox(&f);
    let before_rows = group_create_rows(&f.path, command);
    let held = f
        .gateway
        .pending_group_carrier_route_at(SUBSCRIPTION, probe_at)
        .unwrap();
    assert!(held.probes.is_empty());
    assert_eq!(outbox(&f), before_outbox);
    assert_eq!(group_create_rows(&f.path, command), before_rows);
}

fn refuse_group_member(member: &str) -> Value {
    json!({"rules": [{
        "id": "refuse-group-member",
        "trigger": "sendDispatch",
        "conditions": [{"type": "address", "anyOf": [member]}],
        "actions": ["refuseSend"]
    }]})
}

#[test]
fn a_held_group_route_whose_observation_cannot_verify_is_not_current_and_not_held() {
    let mut f = live_group_fixture();
    let (_conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    rcs_rules(&f, refuse_group_member(GROUP_ALEX));

    // A 1:1 observation is not an admissible group route, so the rule is not what decides here.
    assert!(
        !f.gateway
            .verify_group_carrier_route(command, &rcs_observation(GROUP_ALEX), now_ms())
            .unwrap()
    );
}

#[test]
fn a_stale_group_route_is_still_reported_as_not_current_without_a_hold() {
    let mut f = live_group_fixture();
    let (_conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    let mut stale = rcs_observation(GROUP_ALEX);
    stale.selected_sim_id = "other-sim".into();

    assert!(matches!(
        f.gateway
            .verify_group_carrier_route(command, &stale, now_ms()),
        Ok(false)
    ));
}

/// The ledger row of a picture's first attachment: its state and its failed pre-permit uploads.
fn media_row(path: &Path, command: CommandId) -> (String, i64) {
    raw(path)
        .query_row(
            "SELECT state, upload_failures FROM rcs_media_send_ledger WHERE command_id=? ORDER BY attachment_index LIMIT 1",
            [command.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// A queued picture whose ledger row is materialized by the pending listing, as the host's pass does.
fn listed_picture(f: &mut RcsFixture) -> CommandId {
    let command = queue_picture(f);
    assert!(
        f.gateway
            .pending_rcs_media_commands(now_ms())
            .unwrap()
            .iter()
            .any(|item| item.command_id == command)
    );
    command
}

fn assert_failed_pending_picture_is_held(rules: Value, hold: bool) {
    let mut f = rcs_fixture(RCS_PEER);
    let command = listed_picture(&mut f);
    rcs_rules(&f, rules);
    if hold {
        f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    }
    let before = media_row(&f.path, command);
    assert_eq!(before, ("pending".to_owned(), 0));

    assert!(matches!(
        f.gateway.record_rcs_media_outcome(command, 0, "failed"),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert_eq!(media_row(&f.path, command), before);
}

#[test]
fn a_failed_upload_of_a_refused_pending_picture_writes_nothing() {
    assert_failed_pending_picture_is_held(
        json!({"rules": [{
            "id": "refuse-picture",
            "trigger": "sendDispatch",
            "conditions": [{"type": "address", "anyOf": [RCS_PEER]}],
            "actions": ["refuseSend"]
        }]}),
        false,
    );
}

#[test]
fn a_failed_upload_of_a_held_pending_picture_writes_nothing() {
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    assert_failed_pending_picture_is_held(
        json!({"rules": [{
            "id": "hold-picture",
            "trigger": "sendDispatch",
            "conditions": [{"type": "timeWindow", "startMinute": start, "endMinute": end, "weekdays": []}],
            "actions": ["holdSend"]
        }]}),
        true,
    );
}

#[test]
fn a_failed_upload_of_an_unheld_pending_picture_is_recorded_as_before() {
    let mut f = rcs_fixture(RCS_PEER);
    let command = listed_picture(&mut f);

    f.gateway
        .record_rcs_media_outcome(command, 0, "failed")
        .unwrap();

    assert_eq!(media_row(&f.path, command), ("pending".to_owned(), 1));
}

#[test]
fn a_failed_upload_of_an_already_authorized_picture_is_recorded_even_under_a_hold() {
    let mut f = rcs_fixture(RCS_PEER);
    let command = listed_picture(&mut f);
    f.gateway.mark_rcs_media_uploading(command, 0).unwrap();
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    rcs_rules(
        &f,
        json!({"rules": [{
            "id": "hold-picture",
            "trigger": "sendDispatch",
            "conditions": [{"type": "timeWindow", "startMinute": start, "endMinute": end, "weekdays": []}],
            "actions": ["holdSend"]
        }]}),
    );
    f.gateway.run_phone_rules(now, 0).unwrap();

    f.gateway
        .record_rcs_media_outcome(command, 0, "failed")
        .unwrap();

    assert_eq!(media_row(&f.path, command), ("pending".to_owned(), 1));
}

#[test]
fn a_revoked_writers_refuse_rule_stops_acting_once_retirement_runs_before_the_rules_pass() {
    let mut f = fixture();
    write_rules(&mut f, refuse_address("refuse-known"), now_ms());
    let other_config = config(&f._dir, "other-desktop", &f.vault);
    let other = unlocked(&other_config, &f.vault);
    let queued = other
        .queue_send(
            sms(ConversationId::new(), "from another desktop"),
            route(&f.gateway_cfg),
        )
        .unwrap();
    f.server.upload(&other);
    f.server.sync(&f.gateway);
    assert!(!listed(&f.gateway, queued.command_id));

    f.gateway
        .retire_unattempted_commands_from_producers(&[f.desktop_cfg.device_id])
        .unwrap();
    f.gateway.run_phone_rules(now_ms(), 0).unwrap();

    assert!(listed(&f.gateway, queued.command_id));
    assert_eq!(
        rule_set_rows(&f.gateway_cfg.database_path, f.desktop_cfg.device_id),
        0
    );
}

/// A listed picture held by a window rule, as the host's pass leaves it: its row is still `pending`.
fn held_listed_picture() -> (RcsFixture, CommandId) {
    let mut f = rcs_fixture(RCS_PEER);
    let command = listed_picture(&mut f);
    let now = now_ms();
    let (start, end) = window_around(minute_at(now, 0));
    rcs_rules(
        &f,
        json!({"rules": [{
            "id": "hold-picture",
            "trigger": "sendDispatch",
            "conditions": [{"type": "timeWindow", "startMinute": start, "endMinute": end, "weekdays": []}],
            "actions": ["holdSend"]
        }]}),
    );
    f.gateway.run_phone_rules(now, 0).unwrap();
    (f, command)
}

#[test]
fn a_held_pending_picture_rejected_outcome_is_recorded_as_without_a_rule() {
    let (f, command) = held_listed_picture();

    f.gateway
        .record_rcs_media_outcome(command, 0, "rejected")
        .unwrap();

    assert_eq!(media_row(&f.path, command).0, "refused");
}

#[test]
fn a_held_pending_picture_members_changed_outcome_is_recorded_as_without_a_rule() {
    let (f, command) = held_listed_picture();

    f.gateway
        .record_rcs_media_outcome(command, 0, "members_changed")
        .unwrap();

    assert_eq!(media_row(&f.path, command).0, "refused");
}

#[test]
fn an_unknown_outcome_under_a_hold_keeps_the_ordinary_invalid_outcome_error() {
    let (f, command) = held_listed_picture();

    assert!(matches!(
        f.gateway
            .record_rcs_media_outcome(command, 0, "not-an-outcome"),
        Err(Error::InvalidRequest("RCS media outcome"))
    ));
    assert_eq!(media_row(&f.path, command), ("pending".to_owned(), 0));
}

fn group_status_sequence(path: &Path, command: CommandId) -> Option<i64> {
    raw(path)
        .query_row(
            "SELECT producer_sequence FROM send_status WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
}

#[test]
fn a_retired_group_command_writes_nothing_when_a_later_create_is_ambiguous() {
    let mut f = live_group_fixture();
    let (conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    rcs_rules(&f, refuse_group_member(GROUP_SAM));
    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        1
    );
    f.gateway
        .withdraw_phone_rule_set(f.gateway_id, PLUGIN, now_ms())
        .unwrap();
    raw(&f.path)
        .execute(
            "INSERT INTO rcs_group_create_ledger(conversation_id,command_id,state,attempted_at_ms,outcome_code) VALUES(?,?,'unknown',0,'unknown')",
            params![conversation.to_string(), CommandId::new().to_string()],
        )
        .unwrap();
    let before_outbox = outbox(&f);
    let before_sequence = group_status_sequence(&f.path, command);

    assert!(matches!(
        f.gateway.begin_send_attempt(command).unwrap(),
        PermitDecision::Blocked(PermitBlock::NotReceived)
    ));
    assert_eq!(outbox(&f), before_outbox);
    assert_eq!(group_status_sequence(&f.path, command), before_sequence);
    assert_eq!(group_create_rows(&f.path, command), 0);
}

#[test]
fn an_informational_create_not_rcs_reason_does_not_defer_a_refusal() {
    let mut f = live_group_fixture();
    let (conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    assert!(matches!(
        f.gateway
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Permit(_)
    ));
    f.gateway
        .commit_rcs_group_create(command, r#"{"code":"not_rcs"}"#)
        .unwrap();
    rcs_rules(&f, refuse_group_member(GROUP_SAM));

    let first = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(first.sends_refused, 1);
    let settled = group_status_sequence(&f.path, command);
    assert!(settled.is_some());
    let second = f.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(second.sends_refused, 0);
    assert_eq!(group_status_sequence(&f.path, command), settled);
}

#[test]
fn a_terminal_unknown_group_create_is_not_settled_again_with_another_attribution() {
    let mut f = live_group_fixture();
    let (conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    assert!(matches!(
        f.gateway
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Permit(_)
    ));
    assert_eq!(
        f.gateway
            .commit_rcs_group_create(command, r#"{"code":"created_rcs_group"}"#)
            .unwrap(),
        GroupCreateOutcome::Unknown
    );
    let before_sequence = group_status_sequence(&f.path, command);
    rcs_rules(&f, refuse_group_member(GROUP_SAM));

    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        0
    );
    assert_eq!(group_status_sequence(&f.path, command), before_sequence);
}

fn group_terminal_rows(path: &Path, command: CommandId) -> i64 {
    raw(path)
        .query_row(
            "SELECT COUNT(*) FROM rcs_group_create_terminal WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_direct_create_on_a_retired_command_writes_no_terminal_attribution() {
    let mut f = live_group_fixture();
    let (conversation, command) = queue_group_text(&mut f, &[GROUP_ALEX, GROUP_SAM]);
    rcs_rules(&f, refuse_group_member(GROUP_SAM));
    assert_eq!(
        f.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .sends_refused,
        1
    );
    f.gateway
        .withdraw_phone_rule_set(f.gateway_id, PLUGIN, now_ms())
        .unwrap();
    raw(&f.path)
        .execute(
            "INSERT INTO rcs_group_create_ledger(conversation_id,command_id,state,attempted_at_ms,outcome_code) VALUES(?,?,'unknown',0,'unknown')",
            params![conversation.to_string(), CommandId::new().to_string()],
        )
        .unwrap();
    let before_outbox = outbox(&f);
    let before_sequence = group_status_sequence(&f.path, command);
    let before_terminal = group_terminal_rows(&f.path, command);

    assert!(matches!(
        f.gateway
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::NotFound)
    ));
    assert_eq!(group_terminal_rows(&f.path, command), before_terminal);
    assert_eq!(group_status_sequence(&f.path, command), before_sequence);
    assert_eq!(outbox(&f), before_outbox);
    assert_eq!(group_create_rows(&f.path, command), 0);
}
