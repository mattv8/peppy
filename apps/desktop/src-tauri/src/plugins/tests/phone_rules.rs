//! Phone-rule host methods, checked at the broker with a fake vault. Each check that refuses a
//! call asserts that the port was never reached, so a refused write cannot leave a side effect.

use super::super::broker::{Broker, CallPhase, Identity, InstanceSpec};
use super::super::data_source::test_support::FixtureDataSource;
use super::super::phone::{Gateway, MatchCursor, MatchRow, PhoneRulesPort, StoredRules};
use super::super::storage::{derive_storage_key, PluginStorage};
use peppy_phone_rules::RuleSet;
use peppy_plugin_api::{
    CallContext, HostDispatcher, HostError, HostErrorCode, Permission, PhoneMatch,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const PLUGIN: &str = "com.example.notes";
const OTHER: &str = "com.example.other";
const GATEWAY: &str = "gw-a";

/// A stored set and the status the phone reported for it.
type StoredSet = (Option<RuleSet>, Option<String>);

/// A vault that records every call. `calls` counts all of them, including reads.
#[derive(Default)]
struct FakePort {
    gateways: Vec<Gateway>,
    stored: Mutex<HashMap<(String, String), StoredSet>>,
    matches: Vec<(Uuid, PhoneMatch)>,
    calls: Mutex<usize>,
    writes: Mutex<Vec<(String, String, String, RuleSet)>>,
    withdrawals: Mutex<Vec<(String, String)>>,
    seen_before: Mutex<Vec<Option<MatchCursor>>>,
    seen_limits: Mutex<Vec<u32>>,
}

impl FakePort {
    fn with_gateway() -> Self {
        Self {
            gateways: vec![Gateway {
                id: GATEWAY.into(),
                label: Some("Pixel 8".into()),
            }],
            ..Self::default()
        }
    }

    fn touch(&self) {
        *self.calls.lock().unwrap() += 1;
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }

    fn writes(&self) -> usize {
        self.writes.lock().unwrap().len()
    }

    fn withdrawals(&self) -> usize {
        self.withdrawals.lock().unwrap().len()
    }
}

impl PhoneRulesPort for FakePort {
    fn gateways(&self) -> Result<Vec<Gateway>, HostError> {
        self.touch();
        Ok(self.gateways.clone())
    }

    fn stored(&self, gateway: &str, plugin_id: &str) -> Result<Option<StoredRules>, HostError> {
        self.touch();
        Ok(self
            .stored
            .lock()
            .unwrap()
            .get(&(gateway.to_owned(), plugin_id.to_owned()))
            .map(|(rules, status)| StoredRules {
                rules: rules.clone(),
                withdrawn: false,
                status: status.clone(),
                phone_enabled: Some(true),
            }))
    }

    fn write(
        &self,
        gateway: &str,
        plugin_id: &str,
        plugin_name: &str,
        rules: &RuleSet,
    ) -> Result<bool, HostError> {
        self.touch();
        self.writes.lock().unwrap().push((
            gateway.to_owned(),
            plugin_id.to_owned(),
            plugin_name.to_owned(),
            rules.clone(),
        ));
        Ok(true)
    }

    fn withdraw(&self, gateway: &str, plugin_id: &str) -> Result<bool, HostError> {
        self.touch();
        self.withdrawals
            .lock()
            .unwrap()
            .push((gateway.to_owned(), plugin_id.to_owned()));
        Ok(true)
    }

    fn withdraw_everywhere(&self, _: &str) -> Result<u32, HostError> {
        self.touch();
        Ok(0)
    }

    fn written(&self) -> Result<Vec<(String, String)>, HostError> {
        self.touch();
        Ok(Vec::new())
    }

    fn matches(
        &self,
        _: &str,
        _: &str,
        before: Option<&MatchCursor>,
        limit: u32,
    ) -> Result<Vec<MatchRow>, HostError> {
        self.touch();
        self.seen_before.lock().unwrap().push(before.copied());
        self.seen_limits.lock().unwrap().push(limit);
        Ok(self
            .matches
            .iter()
            .take(limit as usize)
            .map(|(id, record)| MatchRow {
                match_id: *id,
                record: record.clone(),
            })
            .collect())
    }
}

struct Setup {
    broker: Broker,
    instance: u64,
    port: Arc<FakePort>,
    _dir: tempfile::TempDir,
}

fn storage(dir: &std::path::Path) -> Arc<PluginStorage> {
    let profile = peppy_crypto::KeyProfile::new(Uuid::from_u128(9), 1).unwrap();
    let key = derive_storage_key(&[5; 32], &profile, "vault-a", PLUGIN).unwrap();
    Arc::new(PluginStorage::new(
        &dir.join("plugin"),
        key,
        "vault-a",
        PLUGIN,
    ))
}

fn register(broker: &Broker, dir: &std::path::Path, plugin: &str, grants: &[Permission]) -> u64 {
    broker
        .register(InstanceSpec {
            identity: Identity {
                plugin_id: plugin.to_owned(),
                plugin_name: "Notes".to_owned(),
                binding: "vault-a".to_owned(),
                tree_hash: "a".repeat(64),
                grant_revision: 0,
            },
            permissions: grants.to_vec(),
            origins: Vec::new(),
            storage: storage(dir),
        })
        .unwrap()
}

fn setup(grants: &[Permission]) -> Setup {
    setup_with(grants, FakePort::with_gateway())
}

fn setup_with(grants: &[Permission], port: FakePort) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let port = Arc::new(port);
    let broker = Broker::new(Arc::new(FixtureDataSource::default()))
        .with_phone(port.clone(), Arc::default());
    let instance = register(&broker, dir.path(), PLUGIN, grants);
    Setup {
        broker,
        instance,
        port,
        _dir: dir,
    }
}

fn ctx(instance: u64, plugin: &str) -> CallContext {
    CallContext {
        plugin_id: plugin.to_owned(),
        instance,
        generation: 0,
        surface: None,
        conversation_id: None,
        message_id: None,
    }
}

fn call(setup: &Setup, method: &str, args: Value) -> Result<Value, HostError> {
    setup
        .broker
        .call(&ctx(setup.instance, PLUGIN), method, args)
}

fn code(result: Result<Value, HostError>) -> HostErrorCode {
    result.unwrap_err().code
}

fn act(setup: &Setup) {
    setup.broker.set_phase(setup.instance, CallPhase::Action);
}

fn set_args(rules: Vec<Value>) -> Value {
    json!({ "gatewayId": GATEWAY, "rules": rules })
}

fn archive_on_promo() -> Value {
    json!({
        "id": "archive-promo",
        "trigger": "messageReceived",
        "conditions": [{ "type": "bodyContains", "anyOf": ["promo"] }],
        "actions": ["archive"]
    })
}

fn hold_overnight() -> Value {
    json!({
        "id": "hold-night",
        "trigger": "sendDispatch",
        "conditions": [{ "type": "timeWindow", "startMinute": 60, "endMinute": 120 }],
        "actions": ["holdSend"]
    })
}

fn refuse_by_sms() -> Value {
    json!({
        "id": "refuse-sms",
        "trigger": "sendDispatch",
        "conditions": [{ "type": "transport", "anyOf": ["sms"] }],
        "actions": ["refuseSend"]
    })
}

fn from_an_address() -> Value {
    json!({
        "id": "from-bank",
        "trigger": "messageReceived",
        "conditions": [{ "type": "address", "anyOf": ["+15550100"] }],
        "actions": ["archive"]
    })
}

fn record_in_window() -> Value {
    json!({
        "id": "tell-me",
        "trigger": "messageReceived",
        "conditions": [{ "type": "timeWindow", "startMinute": 60, "endMinute": 120 }],
        "actions": ["recordMatch"]
    })
}

#[test]
fn every_phone_method_is_refused_without_phone_rules() {
    let s = setup(&[Permission::MessagesReadAll]);
    let methods = [
        ("phone.gateways", json!({})),
        ("phone.rules.get", json!({ "gatewayId": GATEWAY })),
        ("phone.rules.set", set_args(vec![archive_on_promo()])),
        ("phone.rules.clear", json!({ "gatewayId": GATEWAY })),
        ("phone.matches.page", json!({ "gatewayId": GATEWAY })),
    ];
    for (method, args) in methods {
        assert_eq!(
            code(call(&s, method, args)),
            HostErrorCode::PermissionDenied,
            "{method}"
        );
    }
    assert_eq!(s.port.calls(), 0);
}

#[test]
fn matches_page_also_needs_messages_read_all() {
    let s = setup(&[Permission::PhoneRules]);
    assert_eq!(
        code(call(
            &s,
            "phone.matches.page",
            json!({ "gatewayId": GATEWAY })
        )),
        HostErrorCode::PermissionDenied
    );
    assert_eq!(s.port.calls(), 0);
}

#[test]
fn gateways_list_carries_the_label_only_when_known() {
    let s = setup(&[Permission::PhoneRules]);
    let result = call(&s, "phone.gateways", json!({})).unwrap();
    assert_eq!(
        result,
        json!({ "items": [{ "gatewayId": GATEWAY, "label": "Pixel 8" }] })
    );
}

#[test]
fn set_and_clear_are_refused_during_render_and_reach_no_port() {
    let s = setup(&[Permission::PhoneRules]);
    assert_eq!(
        code(call(
            &s,
            "phone.rules.set",
            set_args(vec![archive_on_promo()])
        )),
        HostErrorCode::PermissionDenied
    );
    assert_eq!(
        code(call(
            &s,
            "phone.rules.clear",
            json!({ "gatewayId": GATEWAY })
        )),
        HostErrorCode::PermissionDenied
    );
    assert_eq!(s.port.calls(), 0);
}

#[test]
fn set_and_clear_from_an_action_reach_the_port_once_each() {
    let s = setup(&[Permission::PhoneRules, Permission::MessagesReadAll]);
    act(&s);
    let set = call(&s, "phone.rules.set", set_args(vec![archive_on_promo()])).unwrap();
    assert_eq!(set, json!({ "changed": true }));
    assert_eq!(s.port.writes(), 1);
    let cleared = call(&s, "phone.rules.clear", json!({ "gatewayId": GATEWAY })).unwrap();
    assert_eq!(cleared, json!({ "changed": true }));
    assert_eq!(s.port.withdrawals(), 1);
}

#[test]
fn sends_and_content_rules_need_their_own_grants_and_reach_no_port_without_them() {
    let cases = [
        ("holdSend", hold_overnight(), Permission::PhoneSends),
        ("refuseSend", refuse_by_sms(), Permission::PhoneSends),
        ("address", from_an_address(), Permission::MessagesReadAll),
        (
            "bodyContains",
            archive_on_promo(),
            Permission::MessagesReadAll,
        ),
        (
            "recordMatch",
            record_in_window(),
            Permission::MessagesReadAll,
        ),
    ];
    for (trigger, rule, needed) in cases {
        let refused = setup(&[Permission::PhoneRules]);
        act(&refused);
        let result = call(&refused, "phone.rules.set", set_args(vec![rule.clone()]));
        assert_eq!(
            code(result),
            HostErrorCode::PermissionDenied,
            "{trigger} without its grant"
        );
        assert_eq!(refused.port.calls(), 0, "{trigger} reached the port");

        let granted = setup(&[Permission::PhoneRules, needed]);
        act(&granted);
        call(&granted, "phone.rules.set", set_args(vec![rule]))
            .unwrap_or_else(|error| panic!("{trigger} with its grant was refused: {error}"));
        assert_eq!(granted.port.writes(), 1, "{trigger}");
    }
}

#[test]
fn an_invalid_rule_set_is_refused_before_any_port_call() {
    let s = setup(&[Permission::PhoneRules, Permission::PhoneSends]);
    act(&s);
    let no_window = json!({
        "id": "hold-anytime",
        "trigger": "sendDispatch",
        "conditions": [{ "type": "transport", "anyOf": ["sms"] }],
        "actions": ["holdSend"]
    });
    assert_eq!(
        code(call(&s, "phone.rules.set", set_args(vec![no_window]))),
        HostErrorCode::InvalidArgs
    );
    assert_eq!(s.port.calls(), 0);
}

#[test]
fn the_written_plugin_identity_is_the_manifest_even_when_args_try_to_change_it() {
    let s = setup(&[Permission::PhoneRules, Permission::MessagesReadAll]);
    act(&s);
    let forged = json!({
        "gatewayId": GATEWAY,
        "rules": [archive_on_promo()],
        "pluginId": "com.example.evil",
        "pluginName": "Bank"
    });
    assert_eq!(
        code(call(&s, "phone.rules.set", forged)),
        HostErrorCode::InvalidArgs
    );
    let forged_rule = {
        let mut rule = archive_on_promo();
        rule["pluginName"] = json!("Bank");
        rule
    };
    assert_eq!(
        code(call(&s, "phone.rules.set", set_args(vec![forged_rule]))),
        HostErrorCode::InvalidArgs
    );
    assert_eq!(s.port.calls(), 0);

    call(&s, "phone.rules.set", set_args(vec![archive_on_promo()])).unwrap();
    let writes = s.port.writes.lock().unwrap();
    assert_eq!(writes[0].1, PLUGIN);
    assert_eq!(writes[0].2, "Notes");
}

#[test]
fn the_eleventh_write_in_a_minute_is_limited() {
    let s = setup(&[Permission::PhoneRules]);
    act(&s);
    for _ in 0..10 {
        call(&s, "phone.rules.clear", json!({ "gatewayId": GATEWAY })).unwrap();
    }
    assert_eq!(
        code(call(
            &s,
            "phone.rules.clear",
            json!({ "gatewayId": GATEWAY })
        )),
        HostErrorCode::LimitExceeded
    );
    assert_eq!(s.port.withdrawals(), 10);
}

#[test]
fn an_unknown_gateway_is_not_found_for_every_gateway_method() {
    let s = setup(&[Permission::PhoneRules, Permission::MessagesReadAll]);
    act(&s);
    let unknown = "gw-unknown";
    for (method, args) in [
        ("phone.rules.get", json!({ "gatewayId": unknown })),
        ("phone.rules.clear", json!({ "gatewayId": unknown })),
        ("phone.matches.page", json!({ "gatewayId": unknown })),
        (
            "phone.rules.set",
            json!({ "gatewayId": unknown, "rules": [archive_on_promo()] }),
        ),
    ] {
        assert_eq!(
            code(call(&s, method, args)),
            HostErrorCode::NotFound,
            "{method}"
        );
    }
    assert_eq!(s.port.writes(), 0);
    assert_eq!(s.port.withdrawals(), 0);
}

#[test]
fn get_maps_each_reported_status_and_an_unknown_one_to_pending() {
    let s = setup(&[Permission::PhoneRules]);
    let cases = [
        (Some("active"), "active"),
        (Some("switched_off"), "switchedOff"),
        (Some("invalid"), "invalid"),
        (Some("over_limit"), "overLimit"),
        (Some("from_a_later_release"), "pending"),
        (None, "pending"),
    ];
    for (reported, expected) in cases {
        s.port.stored.lock().unwrap().insert(
            (GATEWAY.to_owned(), PLUGIN.to_owned()),
            (
                Some(RuleSet { rules: Vec::new() }),
                reported.map(str::to_owned),
            ),
        );
        let result = call(&s, "phone.rules.get", json!({ "gatewayId": GATEWAY })).unwrap();
        assert_eq!(result["status"], json!(expected), "{reported:?}");
        assert_eq!(result["rules"], json!([]));
    }
}

#[test]
fn get_of_a_withdrawn_or_unwritten_set_is_null() {
    let s = setup(&[Permission::PhoneRules]);
    let result = call(&s, "phone.rules.get", json!({ "gatewayId": GATEWAY })).unwrap();
    assert!(result.get("rules").is_none());
    assert!(result.get("status").is_none());
    s.port.stored.lock().unwrap().insert(
        (GATEWAY.to_owned(), PLUGIN.to_owned()),
        (None, Some("active".to_owned())),
    );
    let withdrawn = call(&s, "phone.rules.get", json!({ "gatewayId": GATEWAY })).unwrap();
    assert!(withdrawn.get("rules").is_none());
    assert!(withdrawn.get("status").is_none());
}

#[test]
fn matches_page_round_trips_its_cursor_and_refuses_a_malformed_one() {
    let newest = Uuid::from_u128(2);
    let older = Uuid::from_u128(1);
    let record = |at_ms: i64| PhoneMatch {
        rule_id: "archive-promo".to_owned(),
        trigger: "messageReceived".to_owned(),
        outcomes: vec!["archived".to_owned()],
        at_ms,
        message_id: None,
        command_id: None,
    };
    let port = FakePort {
        matches: vec![(newest, record(2_000)), (older, record(1_000))],
        ..FakePort::with_gateway()
    };
    let s = setup_with(&[Permission::PhoneRules, Permission::MessagesReadAll], port);

    let page = call(
        &s,
        "phone.matches.page",
        json!({ "gatewayId": GATEWAY, "limit": 2 }),
    )
    .unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    let cursor = page["nextBefore"].as_str().unwrap().to_owned();
    assert_eq!(
        MatchCursor::decode(&cursor).unwrap(),
        MatchCursor {
            at_ms: 1_000,
            match_id: older
        }
    );
    call(
        &s,
        "phone.matches.page",
        json!({ "gatewayId": GATEWAY, "before": cursor }),
    )
    .unwrap();
    let seen = s.port.seen_before.lock().unwrap();
    assert_eq!(seen[0], None);
    assert_eq!(
        seen[1],
        Some(MatchCursor {
            at_ms: 1_000,
            match_id: older
        })
    );
    drop(seen);
    assert_eq!(
        code(call(
            &s,
            "phone.matches.page",
            json!({ "gatewayId": GATEWAY, "before": "1000:not-a-uuid" })
        )),
        HostErrorCode::InvalidArgs
    );
}

#[test]
fn matches_page_limits_default_to_fifty_and_must_be_one_to_one_hundred() {
    let s = setup(&[Permission::PhoneRules, Permission::MessagesReadAll]);
    for limit in [0, 101] {
        assert_eq!(
            code(call(
                &s,
                "phone.matches.page",
                json!({ "gatewayId": GATEWAY, "limit": limit })
            )),
            HostErrorCode::InvalidArgs,
            "limit {limit}"
        );
    }
    assert!(call(&s, "phone.matches.page", json!({ "gatewayId": GATEWAY })).is_ok());
    assert!(call(
        &s,
        "phone.matches.page",
        json!({ "gatewayId": GATEWAY, "limit": 100 })
    )
    .is_ok());
    assert_eq!(*s.port.seen_limits.lock().unwrap(), vec![50, 100]);
}

#[test]
fn one_plugin_never_reaches_another_plugins_rule_set() {
    let dir = tempfile::tempdir().unwrap();
    let port = Arc::new(FakePort::with_gateway());
    let broker = Broker::new(Arc::new(FixtureDataSource::default()))
        .with_phone(port.clone(), Arc::default());
    let notes = register(&broker, dir.path(), PLUGIN, &[Permission::PhoneRules]);
    let other = register(&broker, dir.path(), OTHER, &[Permission::PhoneRules]);
    broker.set_phase(notes, CallPhase::Action);
    broker.set_phase(other, CallPhase::Action);

    broker
        .call(
            &ctx(other, OTHER),
            "phone.rules.clear",
            json!({ "gatewayId": GATEWAY }),
        )
        .unwrap();
    let withdrawals = port.withdrawals.lock().unwrap();
    assert_eq!(withdrawals[0], (GATEWAY.to_owned(), OTHER.to_owned()));
    drop(withdrawals);

    assert_eq!(
        broker
            .call(
                &ctx(notes, OTHER),
                "phone.rules.clear",
                json!({ "gatewayId": GATEWAY })
            )
            .unwrap_err()
            .code,
        HostErrorCode::Stale
    );
}

#[test]
fn a_reloaded_instance_shares_the_write_budget() {
    let setup = setup(&[Permission::PhoneRules]);
    act(&setup);
    for _ in 0..10 {
        call(&setup, "phone.rules.clear", json!({ "gatewayId": GATEWAY })).unwrap();
    }
    setup.broker.retire(setup.instance);
    let reloaded = register(
        &setup.broker,
        setup._dir.path(),
        PLUGIN,
        &[Permission::PhoneRules],
    );
    setup.broker.set_phase(reloaded, CallPhase::Action);
    let result = setup.broker.call(
        &ctx(reloaded, PLUGIN),
        "phone.rules.clear",
        json!({ "gatewayId": GATEWAY }),
    );
    assert_eq!(code(result), HostErrorCode::LimitExceeded);
}

#[test]
fn the_name_written_to_the_phone_has_no_bidi_controls() {
    let dir = tempfile::tempdir().unwrap();
    let port = Arc::new(FakePort::with_gateway());
    let broker = Broker::new(Arc::new(FixtureDataSource::default()))
        .with_phone(port.clone(), Arc::default());
    let instance = broker
        .register(InstanceSpec {
            identity: Identity {
                plugin_id: PLUGIN.to_owned(),
                plugin_name: "Notes\u{202e}gnp\u{2066}x".to_owned(),
                binding: "vault-a".to_owned(),
                tree_hash: "a".repeat(64),
                grant_revision: 0,
            },
            permissions: vec![Permission::PhoneRules],
            origins: Vec::new(),
            storage: storage(dir.path()),
        })
        .unwrap();
    broker.set_phase(instance, CallPhase::Action);
    let night = json!({
        "id": "night",
        "trigger": "messageReceived",
        "conditions": [{ "type": "timeWindow", "startMinute": 60, "endMinute": 120 }],
        "actions": ["archive"]
    });
    broker
        .call(
            &ctx(instance, PLUGIN),
            "phone.rules.set",
            set_args(vec![night]),
        )
        .unwrap();
    let writes = port.writes.lock().unwrap();
    assert_eq!(writes[0].2, "Notes gnp x");
}
