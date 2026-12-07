//! Phone-rule records: gateway capability publication, desktop rule-set writes, last-writer-wins
//! merge, withdrawal, gateway state and match reports, quarantine of forged records, and locked
//! clients. Records travel through the shared in-memory `Server`; where a test must forge a
//! producer it seals the envelope directly, as any vault device could.
mod common;

use common::*;
use peppy_client_core::phone_rules::PHONE_RULES_REPUBLISH_FLOOR_MS;
use peppy_client_core::phone_rules::PhoneRuleWrite;
use peppy_client_core::phone_rules::payload::{
    PhoneRuleMatchRecord, PhoneRuleSetRecord, PhoneRuleStateEntry, PhoneRuleStateRecord,
};
use peppy_crypto::{KeyPurpose, derive_purpose_key, derive_root_key, encrypt};
use peppy_phone_rules::RuleSet;
use rusqlite::{Connection, params};
use serde_json::json;
use std::path::Path;
use tempfile::TempDir;
use uuid::Uuid;

const NOW: i64 = 1_800_000_000_000;
const PLUGIN: &str = "dev.peppy.rules";
const NAME: &str = "Rules";
const FLOOR: i64 = PHONE_RULES_REPUBLISH_FLOOR_MS;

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

fn rules(address: &str) -> RuleSet {
    serde_json::from_value(json!({
        "rules": [{
            "id": "archive-known",
            "trigger": "messageReceived",
            "conditions": [{"type": "address", "anyOf": [address]}],
            "actions": ["archive"]
        }]
    }))
    .unwrap()
}

/// Seals arbitrary plaintext as an authenticated Event from `producer`.
fn seal(vault: &Vault, producer: DeviceId, sequence: u64, plain: &[u8]) -> Envelope {
    let root = derive_root_key(PASSPHRASE, &vault.profile).unwrap();
    let key = derive_purpose_key(&root, &vault.profile, KeyPurpose::Event).unwrap();
    let mut envelope = Envelope {
        owner_only: false,
        protocol_version: 1,
        envelope_id: EnvelopeId::new(),
        command_id: None,
        vault_id: vault.id,
        producer_device_id: producer,
        producer_sequence: SourceSequence(sequence),
        key_epoch: 1,
        crypto_suite: vault.profile.crypto_suite,
        profile_fingerprint: vault.profile.fingerprint().unwrap(),
        purpose: EnvelopePurpose::Event,
        route: None,
        compaction: None,
        origin_tag: None,
        ciphertext: Vec::new(),
    };
    let encrypted = encrypt(&key, &envelope.aad_bytes().unwrap(), plain).unwrap();
    envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
    envelope
}

fn forge(vault: &Vault, producer: DeviceId, sequence: u64, payload: &PrivatePayload) -> Envelope {
    seal(
        vault,
        producer,
        sequence,
        &serde_json::to_vec(payload).unwrap(),
    )
}

/// Ingests `envelopes` after the client's receive cursor, then applies them.
fn ingest(client: &Client, envelopes: &[Envelope]) -> ApplyReport {
    let start = client.receive_cursor().unwrap().0;
    for (index, envelope) in envelopes.iter().enumerate() {
        let cursor = Cursor(start + index as u64 + 1);
        assert_eq!(
            client.ingest(envelope, cursor).unwrap(),
            IngestResult::Journaled
        );
    }
    client.apply_pending(1_000).unwrap()
}

fn set_record(
    gateway: DeviceId,
    writer: DeviceId,
    revision: u64,
    withdrawn: bool,
    rule_set: serde_json::Value,
) -> PrivatePayload {
    PrivatePayload::PhoneRuleSet(PhoneRuleSetRecord {
        gateway_device_id: gateway,
        plugin_id: PLUGIN.into(),
        plugin_name: NAME.into(),
        writer_device_id: writer,
        logical_revision: revision,
        withdrawn,
        rule_set,
    })
}

fn stored_row(path: &Path, gateway: DeviceId, writer: DeviceId) -> (bool, bool, String) {
    raw(path)
        .query_row(
            "SELECT valid,withdrawn,rule_set_json FROM phone_rule_sets \
             WHERE gateway_device_id=?1 AND plugin_id=?2 AND writer_device_id=?3",
            params![gateway.to_string(), PLUGIN, writer.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn stored_revision(path: &Path, gateway: DeviceId, writer: DeviceId) -> i64 {
    raw(path)
        .query_row(
            "SELECT logical_revision FROM phone_rule_sets \
             WHERE gateway_device_id=?1 AND plugin_id=?2 AND writer_device_id=?3",
            params![gateway.to_string(), PLUGIN, writer.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

fn row_count(path: &Path, sql: &str) -> i64 {
    raw(path).query_row(sql, [], |row| row.get(0)).unwrap()
}

fn publish_gateway(server: &mut Server, gateway: &Client) {
    assert!(gateway.publish_phone_rules_capability(NOW).unwrap());
    server.upload(gateway);
}

fn queued(client: &Client) -> usize {
    client.pending_outbox().unwrap().len()
}

/// A desktop that has synced a gateway's capability, ready to write rule sets for it.
fn desktop_for(
    server: &mut Server,
    dir: &TempDir,
    vault: &Vault,
    name: &str,
) -> (Client, ClientConfig) {
    let cfg = config(dir, name, vault);
    let desktop = unlocked(&cfg, vault);
    server.sync(&desktop);
    (desktop, cfg)
}

fn match_record(gateway: DeviceId, writer: DeviceId, id: u128, at_ms: i64) -> PrivatePayload {
    PrivatePayload::PhoneRuleMatch(PhoneRuleMatchRecord {
        gateway_device_id: gateway,
        match_id: Uuid::from_u128(id),
        plugin_id: PLUGIN.into(),
        writer_device_id: writer,
        rule_id: "archive-known".into(),
        trigger: "messageReceived".into(),
        outcomes: vec!["archived".into()],
        message_id: Some(MessageId(Uuid::from_u128(id + 10_000))),
        command_id: None,
        at_ms,
    })
}

#[test]
fn gateway_capability_is_listed_and_republished_only_after_the_floor() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let desktop = unlocked(&config(&dir, "desktop", &vault), &vault);
    let mut server = Server::default();

    let before = queued(&gateway);
    assert!(gateway.publish_phone_rules_capability(NOW).unwrap());
    assert_eq!(queued(&gateway), before + 1);
    assert!(!gateway.publish_phone_rules_capability(NOW + 1).unwrap());
    assert!(
        !gateway
            .publish_phone_rules_capability(NOW + FLOOR - 1)
            .unwrap()
    );
    assert_eq!(queued(&gateway), before + 1);
    assert!(gateway.publish_phone_rules_capability(NOW + FLOOR).unwrap());
    assert_eq!(queued(&gateway), before + 2);

    server.upload(&gateway);
    server.sync(&desktop);
    assert_eq!(
        desktop.phone_rule_gateways().unwrap(),
        vec![gateway_cfg.device_id]
    );
}

#[test]
fn rule_sets_require_a_gateway_capability() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let _gateway = unlocked(&gateway_cfg, &vault);
    let desktop = unlocked(&config(&dir, "desktop", &vault), &vault);
    let result = desktop.set_phone_rule_set(
        gateway_cfg.device_id,
        PLUGIN,
        NAME,
        &rules("+15555550100"),
        NOW,
    );
    assert_invalid_request(result);
}

#[test]
fn valid_rule_set_reaches_the_gateway_row_and_is_stored_valid() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &gateway);
    let (desktop, desktop_cfg) = desktop_for(&mut server, &dir, &vault, "desktop");

    let write = desktop
        .set_phone_rule_set(
            gateway_cfg.device_id,
            PLUGIN,
            NAME,
            &rules("+15555550100"),
            NOW,
        )
        .unwrap();
    assert_eq!(
        write,
        PhoneRuleWrite::Written {
            logical_revision: NOW as u64
        }
    );
    server.upload(&desktop);
    server.sync(&gateway);

    let (valid, withdrawn, _) = stored_row(
        &gateway_cfg.database_path,
        gateway_cfg.device_id,
        desktop_cfg.device_id,
    );
    assert!(valid);
    assert!(!withdrawn);
    let view = desktop
        .phone_rule_set(gateway_cfg.device_id, PLUGIN)
        .unwrap()
        .unwrap();
    assert_eq!(view.rule_set, Some(rules("+15555550100")));
    assert_eq!(view.logical_revision, NOW as u64);
}

#[test]
fn identical_write_is_unchanged_and_revisions_follow_now_and_the_stored_row() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &gateway);
    let (desktop, desktop_cfg) = desktop_for(&mut server, &dir, &vault, "desktop");
    let gw = gateway_cfg.device_id;
    let set = |address: &str, now: i64| {
        desktop
            .set_phone_rule_set(gw, PLUGIN, NAME, &rules(address), now)
            .unwrap()
    };

    assert_eq!(
        set("+15555550100", NOW),
        PhoneRuleWrite::Written {
            logical_revision: NOW as u64
        }
    );
    let before = queued(&desktop);
    assert_eq!(set("+15555550100", NOW + 10), PhoneRuleWrite::Unchanged);
    assert_eq!(queued(&desktop), before);
    assert_eq!(
        set("+15555550101", NOW + 5),
        PhoneRuleWrite::Written {
            logical_revision: (NOW + 5) as u64
        }
    );
    assert_eq!(
        set("+15555550102", NOW),
        PhoneRuleWrite::Written {
            logical_revision: (NOW + 6) as u64
        }
    );
    server.upload(&desktop);
    server.sync(&gateway);
    assert_eq!(
        stored_revision(&gateway_cfg.database_path, gw, desktop_cfg.device_id),
        NOW + 6
    );
}

#[test]
fn two_desktops_keep_separate_rows_for_one_plugin() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &gateway);
    let (first, first_cfg) = desktop_for(&mut server, &dir, &vault, "first");
    let (second, _) = desktop_for(&mut server, &dir, &vault, "second");
    let gw = gateway_cfg.device_id;
    first
        .set_phone_rule_set(gw, PLUGIN, NAME, &rules("+15555550100"), NOW)
        .unwrap();
    second
        .set_phone_rule_set(gw, PLUGIN, NAME, &rules("+15555550101"), NOW)
        .unwrap();
    server.upload(&first);
    server.upload(&second);
    server.sync(&gateway);

    assert_eq!(
        row_count(
            &gateway_cfg.database_path,
            "SELECT COUNT(*) FROM phone_rule_sets WHERE valid=1"
        ),
        2
    );
    assert!(stored_row(&gateway_cfg.database_path, gw, first_cfg.device_id).0);
}

#[test]
fn record_written_by_another_device_is_quarantined() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let reader = unlocked(&config(&dir, "reader", &vault), &vault);
    let gateway = DeviceId::new();
    let producer = DeviceId::new();
    let forged = forge(
        &vault,
        producer,
        1,
        &set_record(
            gateway,
            DeviceId::new(),
            NOW as u64,
            false,
            json!({"rules": []}),
        ),
    );
    let report = ingest(&reader, &[forged]);
    assert_eq!((report.applied, report.quarantined), (0, 1));
    assert!(
        reader
            .quarantined()
            .unwrap()
            .iter()
            .all(|record| record.reason == QuarantineReason::InvalidPayload)
    );
}

#[test]
fn invalid_and_future_rule_sets_replace_older_and_older_revisions_are_ignored() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let reader_cfg = config(&dir, "reader", &vault);
    let reader = unlocked(&reader_cfg, &vault);
    let gateway = DeviceId::new();
    let desktop = DeviceId::new();
    let valid = json!({"rules": [{"id": "archive-known", "trigger": "messageReceived",
        "conditions": [{"type": "address", "anyOf": ["+15555550100"]}], "actions": ["archive"]}]});
    let no_conditions = json!({"rules": [{"id": "x", "trigger": "messageReceived",
        "conditions": [], "actions": ["archive"]}]});
    let future = json!({"rules": [{"id": "x", "trigger": "messageReceived",
        "conditions": [{"type": "weather"}], "actions": ["archive"]}]});
    let envelopes = [
        forge(
            &vault,
            desktop,
            1,
            &set_record(gateway, desktop, 10, false, valid.clone()),
        ),
        forge(
            &vault,
            desktop,
            2,
            &set_record(gateway, desktop, 20, false, no_conditions),
        ),
        forge(
            &vault,
            desktop,
            3,
            &set_record(gateway, desktop, 15, false, valid),
        ),
        forge(
            &vault,
            desktop,
            4,
            &set_record(gateway, desktop, 30, false, future),
        ),
    ];
    let report = ingest(&reader, &envelopes);
    assert_eq!((report.applied, report.quarantined), (4, 0));

    let (valid_flag, withdrawn, json) = stored_row(&reader_cfg.database_path, gateway, desktop);
    assert!(!valid_flag);
    assert!(!withdrawn);
    assert!(json.contains("weather"));
    assert_eq!(
        stored_revision(&reader_cfg.database_path, gateway, desktop),
        30
    );
}

#[test]
fn withdraw_marks_both_sides_and_writes_once() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &gateway);
    let (desktop, desktop_cfg) = desktop_for(&mut server, &dir, &vault, "desktop");
    let gw = gateway_cfg.device_id;
    desktop
        .set_phone_rule_set(gw, PLUGIN, NAME, &rules("+15555550100"), NOW)
        .unwrap();
    server.upload(&desktop);
    server.sync(&gateway);

    assert!(
        desktop
            .withdraw_phone_rule_set(gw, PLUGIN, NOW + 1)
            .unwrap()
    );
    let view = desktop.phone_rule_set(gw, PLUGIN).unwrap().unwrap();
    assert!(view.withdrawn);
    assert_eq!(view.rule_set, None);
    let before = queued(&desktop);
    assert!(
        !desktop
            .withdraw_phone_rule_set(gw, PLUGIN, NOW + 2)
            .unwrap()
    );
    assert_eq!(queued(&desktop), before);
    assert!(
        !desktop
            .withdraw_phone_rule_set(gw, "dev.peppy.other", NOW + 2)
            .unwrap()
    );
    server.upload(&desktop);
    server.sync(&gateway);

    let (valid, withdrawn, json) =
        stored_row(&gateway_cfg.database_path, gw, desktop_cfg.device_id);
    assert_eq!((valid, withdrawn, json.as_str()), (false, true, "null"));
}

#[test]
fn written_sets_include_only_this_devices_live_sets_in_order() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway-written", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &gateway);
    let (desktop, _) = desktop_for(&mut server, &dir, &vault, "desktop-written");
    let (other, _) = desktop_for(&mut server, &dir, &vault, "other-written");
    let gw = gateway_cfg.device_id;
    desktop
        .set_phone_rule_set(gw, "dev.peppy.z", NAME, &rules("+15555550100"), NOW)
        .unwrap();
    desktop
        .set_phone_rule_set(gw, "dev.peppy.a", NAME, &rules("+15555550100"), NOW)
        .unwrap();
    other
        .set_phone_rule_set(gw, "dev.peppy.other", NAME, &rules("+15555550100"), NOW)
        .unwrap();
    server.upload(&other);
    server.sync(&desktop);
    assert_eq!(
        desktop.phone_rule_sets_written().unwrap(),
        vec![(gw, "dev.peppy.a".into()), (gw, "dev.peppy.z".into())]
    );
    desktop
        .withdraw_phone_rule_set(gw, "dev.peppy.a", NOW + 1)
        .unwrap();
    assert_eq!(
        desktop.phone_rule_sets_written().unwrap(),
        vec![(gw, "dev.peppy.z".into())]
    );
}

#[test]
fn withdraw_all_covers_every_gateway_once() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let first_cfg = config(&dir, "first-gateway", &vault);
    let second_cfg = config(&dir, "second-gateway", &vault);
    let first_gateway = unlocked(&first_cfg, &vault);
    let second_gateway = unlocked(&second_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &first_gateway);
    publish_gateway(&mut server, &second_gateway);
    let (desktop, _) = desktop_for(&mut server, &dir, &vault, "desktop");
    desktop
        .set_phone_rule_set(
            first_cfg.device_id,
            PLUGIN,
            NAME,
            &rules("+15555550100"),
            NOW,
        )
        .unwrap();
    desktop
        .set_phone_rule_set(
            second_cfg.device_id,
            PLUGIN,
            NAME,
            &rules("+15555550101"),
            NOW,
        )
        .unwrap();

    assert_eq!(
        desktop.withdraw_phone_rule_sets(PLUGIN, NOW + 1).unwrap(),
        2
    );
    assert_eq!(
        desktop.withdraw_phone_rule_sets(PLUGIN, NOW + 2).unwrap(),
        0
    );
}

#[test]
fn state_from_another_device_is_quarantined() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let reader = unlocked(&config(&dir, "reader", &vault), &vault);
    let gateway = DeviceId::new();
    let forged = forge(
        &vault,
        DeviceId::new(),
        1,
        &state_record(gateway, 1, "active"),
    );
    let report = ingest(&reader, &[forged]);
    assert_eq!((report.applied, report.quarantined), (0, 1));
}

fn state_record(gateway: DeviceId, revision: u64, status: &str) -> PrivatePayload {
    PrivatePayload::PhoneRuleState(PhoneRuleStateRecord {
        gateway_device_id: gateway,
        master_enabled: true,
        entries: vec![PhoneRuleStateEntry {
            plugin_id: PLUGIN.into(),
            writer_device_id: DeviceId::new(),
            logical_revision: revision,
            status: status.into(),
        }],
        observed_at_ms: NOW,
    })
}

#[test]
fn gateway_state_status_shows_only_for_the_reported_revision() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let reader_cfg = config(&dir, "reader", &vault);
    let reader = unlocked(&reader_cfg, &vault);
    let gateway = DeviceId::new();
    let writer = reader_cfg.device_id;
    let set = forge(
        &vault,
        writer,
        1,
        &set_record(gateway, writer, 40, false, json!({"rules": []})),
    );
    ingest(&reader, &[set]);
    let state = |revision: u64, status: &str, sequence: u64| {
        forge(
            &vault,
            gateway,
            sequence,
            &PrivatePayload::PhoneRuleState(PhoneRuleStateRecord {
                gateway_device_id: gateway,
                master_enabled: false,
                entries: vec![PhoneRuleStateEntry {
                    plugin_id: PLUGIN.into(),
                    writer_device_id: writer,
                    logical_revision: revision,
                    status: status.into(),
                }],
                observed_at_ms: NOW,
            }),
        )
    };
    ingest(&reader, &[state(39, "active", 1)]);
    let stale = reader.phone_rule_set(gateway, PLUGIN).unwrap().unwrap();
    assert_eq!((stale.status, stale.master_enabled), (None, Some(false)));
    ingest(&reader, &[state(40, "switched_off", 2)]);
    let current = reader.phone_rule_set(gateway, PLUGIN).unwrap().unwrap();
    assert_eq!(current.status.as_deref(), Some("switched_off"));
}

#[test]
fn match_from_another_device_is_quarantined_duplicates_are_ignored_and_pages_are_bounded() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let reader_cfg = config(&dir, "reader", &vault);
    let reader = unlocked(&reader_cfg, &vault);
    let gateway = DeviceId::new();
    let me = reader_cfg.device_id;
    let forged_by_other = forge(
        &vault,
        DeviceId::new(),
        1,
        &match_record(gateway, me, 900, 1),
    );
    assert_eq!(ingest(&reader, &[forged_by_other]).quarantined, 1);

    let report = ingest(
        &reader,
        &[
            forge(&vault, gateway, 2, &match_record(gateway, me, 900, 1)),
            forge(&vault, gateway, 3, &match_record(gateway, me, 900, 999_999)),
            forge(&vault, gateway, 4, &match_record(gateway, me, 901, 2)),
            forge(&vault, gateway, 5, &match_record(gateway, me, 902, 3)),
        ],
    );
    assert_eq!((report.applied, report.quarantined), (4, 0));
    let stored = reader
        .phone_rule_matches(gateway, PLUGIN, None, 100)
        .unwrap();
    assert_eq!(
        stored.iter().map(|m| m.at_ms).collect::<Vec<_>>(),
        vec![3, 2, 1]
    );
    assert_eq!(stored[2].match_id, Uuid::from_u128(900));
    assert_eq!(stored[0].outcomes, vec!["archived".to_string()]);
    assert_eq!(
        stored[0].message_id,
        Some(MessageId(Uuid::from_u128(902 + 10_000)))
    );

    let first_page = reader.phone_rule_matches(gateway, PLUGIN, None, 2).unwrap();
    assert_eq!(
        first_page.iter().map(|m| m.at_ms).collect::<Vec<_>>(),
        vec![3, 2]
    );
    let last = first_page.last().unwrap();
    let cursor = Some((last.at_ms, last.match_id));
    let second_page = reader
        .phone_rule_matches(gateway, PLUGIN, cursor, 2)
        .unwrap();
    assert_eq!(
        second_page.iter().map(|m| m.at_ms).collect::<Vec<_>>(),
        vec![1]
    );
    assert!(
        reader
            .phone_rule_matches(gateway, PLUGIN, Some((1, Uuid::from_u128(900))), 2)
            .unwrap()
            .is_empty()
    );
    assert!(reader.phone_rule_matches(gateway, PLUGIN, None, 0).is_err());
    assert!(
        reader
            .phone_rule_matches(gateway, PLUGIN, None, 101)
            .is_err()
    );
}

#[test]
fn malformed_phone_rule_body_is_invalid_payload_not_unknown() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let reader = unlocked(&config(&dir, "reader", &vault), &vault);
    let body = json!({"kind": "phone_rule_set", "gateway_device_id": "not-a-uuid"});
    let envelope = seal(
        &vault,
        DeviceId::new(),
        1,
        &serde_json::to_vec(&body).unwrap(),
    );
    let report = ingest(&reader, &[envelope]);
    assert_eq!((report.applied, report.quarantined), (0, 1));
    let records = reader.quarantined().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].reason, QuarantineReason::InvalidPayload);
}

#[test]
fn locked_client_writes_return_keys_unavailable() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let locked = open(&config(&dir, "locked", &vault));
    let gateway = DeviceId::new();
    assert!(!locked.publish_phone_rules_capability(NOW).unwrap());
    assert!(matches!(
        locked.set_phone_rule_set(gateway, PLUGIN, NAME, &rules("+15555550100"), NOW),
        Err(Error::KeysUnavailable)
    ));
    assert!(matches!(
        locked.withdraw_phone_rule_set(gateway, PLUGIN, NOW),
        Err(Error::KeysUnavailable)
    ));
    assert!(matches!(
        locked.withdraw_phone_rule_sets(PLUGIN, NOW),
        Err(Error::KeysUnavailable)
    ));
}

#[test]
fn equal_revisions_keep_the_higher_producer_sequence_whatever_the_arrival_order() {
    let vault = Vault::new();
    let dir = TempDir::new().unwrap();
    let writer_config = config(&dir, "writer-equal", &vault);
    let reader_config = config(&dir, "reader-equal", &vault);
    let reader = unlocked(&reader_config, &vault);
    let writer = writer_config.device_id;
    let gateway = reader_config.device_id;
    let named = |name: &str| {
        PrivatePayload::PhoneRuleSet(PhoneRuleSetRecord {
            gateway_device_id: gateway,
            plugin_id: PLUGIN.into(),
            plugin_name: name.into(),
            writer_device_id: writer,
            logical_revision: 5,
            withdrawn: false,
            rule_set: json!({"rules": []}),
        })
    };
    let name_of = || -> String {
        raw(&reader_config.database_path)
            .query_row(
                "SELECT plugin_name FROM phone_rule_sets WHERE gateway_device_id=? AND plugin_id=? AND writer_device_id=?",
                params![gateway.to_string(), PLUGIN, writer.to_string()],
                |row| row.get(0),
            )
            .unwrap()
    };

    ingest(&reader, &[forge(&vault, writer, 3, &named("Newer"))]);
    assert_eq!(name_of(), "Newer");
    ingest(&reader, &[forge(&vault, writer, 2, &named("Older"))]);
    assert_eq!(name_of(), "Newer");
}

#[test]
fn a_written_set_is_withdrawable_after_its_gateways_capability_row_is_gone() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway-lapsed", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();
    publish_gateway(&mut server, &gateway);
    let (desktop, desktop_cfg) = desktop_for(&mut server, &dir, &vault, "desktop-lapsed");
    let gw = gateway_cfg.device_id;
    desktop
        .set_phone_rule_set(gw, PLUGIN, NAME, &rules("+15555550100"), NOW)
        .unwrap();
    raw(&desktop_cfg.database_path)
        .execute(
            "DELETE FROM phone_rules_capabilities WHERE device_id=?",
            params![gw.to_string()],
        )
        .unwrap();
    assert!(desktop.phone_rule_gateways().unwrap().is_empty());
    assert_eq!(
        desktop.phone_rule_sets_written().unwrap(),
        vec![(gw, PLUGIN.to_string())]
    );
    desktop
        .withdraw_phone_rule_set(gw, PLUGIN, NOW + 1)
        .unwrap();
    assert!(desktop.phone_rule_sets_written().unwrap().is_empty());
}
