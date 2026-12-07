use peppy_plugin_api::{
    Action, Condition, Permission, PhoneGateway, PhoneGatewaysResult, PhoneMatch,
    PhoneMatchesPageArgs, PhoneMatchesPageResult, PhoneRulesClearArgs, PhoneRulesGetArgs,
    PhoneRulesGetResult, PhoneRulesSetArgs, PhoneRulesStatus, PhoneRulesWriteResult, RuleSet,
    RuleTransport, Trigger, Weekday, phone_rules_required_permissions,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, serde_json::Error> {
    serde_json::from_value(value)
}

fn rule_set(rules: Value) -> RuleSet {
    parse(json!({ "rules": rules })).expect("rule set parses")
}

#[test]
fn phone_gateways_use_camel_case_and_refuse_unknown_fields() {
    let value = json!({
        "items": [{"gatewayId": "gw-1", "label": "Office phone"}, {"gatewayId": "gw-2"}]
    });
    let parsed: PhoneGatewaysResult = parse(value.clone()).expect("parses");
    assert_eq!(
        parsed.items[1],
        PhoneGateway {
            gateway_id: "gw-2".into(),
            label: None,
        }
    );
    assert_eq!(serde_json::to_value(&parsed).expect("serializes"), value);
    assert!(parse::<PhoneGatewaysResult>(json!({"items": [], "extra": 1})).is_err());
    assert!(parse::<PhoneGateway>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());
}

#[test]
fn rules_status_uses_camel_case_wire_names() {
    let cases = [
        ("pending", PhoneRulesStatus::Pending),
        ("active", PhoneRulesStatus::Active),
        ("switchedOff", PhoneRulesStatus::SwitchedOff),
        ("invalid", PhoneRulesStatus::Invalid),
        ("overLimit", PhoneRulesStatus::OverLimit),
    ];
    for (wire, status) in cases {
        assert_eq!(
            serde_json::to_value(status).expect("serializes"),
            json!(wire)
        );
        assert_eq!(
            parse::<PhoneRulesStatus>(json!(wire)).expect("parses"),
            status
        );
    }
    assert!(parse::<PhoneRulesStatus>(json!("unknown")).is_err());
}

#[test]
fn rules_get_result_omits_unset_fields_and_round_trips() {
    let empty = PhoneRulesGetResult {
        rules: None,
        status: None,
        phone_enabled: None,
    };
    assert_eq!(serde_json::to_value(&empty).expect("serializes"), json!({}));

    let value = json!({
        "rules": [{
            "id": "bank",
            "trigger": "messageReceived",
            "conditions": [{"type": "address", "anyOf": ["My Bank"]}],
            "actions": ["archive"]
        }],
        "status": "active",
        "phoneEnabled": true
    });
    let parsed: PhoneRulesGetResult = parse(value.clone()).expect("parses");
    assert_eq!(parsed.status, Some(PhoneRulesStatus::Active));
    assert_eq!(parsed.phone_enabled, Some(true));
    assert_eq!(serde_json::to_value(parsed).expect("serializes"), value);
    assert!(parse::<PhoneRulesGetResult>(json!({"status": "active", "extra": 1})).is_err());
}

#[test]
fn rules_get_clear_and_write_args_refuse_unknown_fields() {
    let get: PhoneRulesGetArgs = parse(json!({"gatewayId": "gw-1"})).expect("parses");
    assert_eq!(get.gateway_id, "gw-1");
    assert!(parse::<PhoneRulesGetArgs>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());

    let clear: PhoneRulesClearArgs = parse(json!({"gatewayId": "gw-1"})).expect("parses");
    assert_eq!(clear.gateway_id, "gw-1");
    assert!(parse::<PhoneRulesClearArgs>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());

    let write: PhoneRulesWriteResult = parse(json!({"changed": false})).expect("parses");
    assert!(!write.changed);
    assert!(parse::<PhoneRulesWriteResult>(json!({"changed": false, "extra": 1})).is_err());
}

#[test]
fn rules_set_args_accept_every_condition_type_and_round_trip() {
    let value = json!({
        "gatewayId": "gw-1",
        "rules": [
            {
                "id": "bank",
                "trigger": "messageReceived",
                "conditions": [
                    {"type": "address", "anyOf": ["My Bank"]},
                    {"type": "bodyContains", "anyOf": ["statement ready"]},
                    {"type": "timeWindow", "startMinute": 540, "endMinute": 1020, "weekdays": ["mon"]}
                ],
                "actions": ["archive", "recordMatch"]
            },
            {
                "id": "hold-night",
                "trigger": "sendDispatch",
                "conditions": [
                    {"type": "transport", "anyOf": ["sms", "rcs"]},
                    {"type": "timeWindow", "startMinute": 0, "endMinute": 300, "weekdays": []}
                ],
                "actions": ["holdSend"]
            }
        ]
    });
    let parsed: PhoneRulesSetArgs = parse(value.clone()).expect("parses");
    assert_eq!(parsed.gateway_id, "gw-1");
    assert_eq!(parsed.rules[0].trigger, Trigger::MessageReceived);
    assert_eq!(
        parsed.rules[0].conditions,
        vec![
            Condition::Address {
                any_of: vec!["My Bank".into()],
            },
            Condition::BodyContains {
                any_of: vec!["statement ready".into()],
            },
            Condition::TimeWindow {
                start_minute: 540,
                end_minute: 1020,
                weekdays: vec![Weekday::Mon],
            },
        ]
    );
    assert_eq!(
        parsed.rules[1].conditions[0],
        Condition::Transport {
            any_of: vec![RuleTransport::Sms, RuleTransport::Rcs],
        }
    );
    assert_eq!(parsed.rules[1].actions, vec![Action::HoldSend]);
    assert_eq!(serde_json::to_value(&parsed).expect("serializes"), value);
    assert!(
        parse::<PhoneRulesSetArgs>(json!({"gatewayId": "gw-1", "rules": [], "extra": 1})).is_err()
    );
}

#[test]
fn matches_page_args_and_result_use_camel_case_and_refuse_unknown_fields() {
    let args: PhoneMatchesPageArgs = parse(json!({
        "gatewayId": "gw-1",
        "before": "cursor-1",
        "limit": 20
    }))
    .expect("parses");
    assert_eq!(args.limit, Some(20));
    assert!(parse::<PhoneMatchesPageArgs>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());

    let page_value = json!({
        "items": [{
            "ruleId": "bank",
            "trigger": "messageReceived",
            "outcomes": ["archived", "recorded"],
            "atMs": 1_764_979_200_000i64,
            "messageId": "m-1"
        }],
        "nextBefore": "cursor-2"
    });
    let page: PhoneMatchesPageResult = parse(page_value.clone()).expect("parses");
    assert_eq!(page.next_before.as_deref(), Some("cursor-2"));
    assert_eq!(serde_json::to_value(&page).expect("serializes"), page_value);
    assert!(parse::<PhoneMatchesPageResult>(json!({"items": [], "extra": 1})).is_err());
}

#[test]
fn phone_match_time_is_a_number_of_milliseconds() {
    let value = json!({
        "ruleId": "hold-night",
        "trigger": "sendDispatch",
        "outcomes": ["held"],
        "atMs": 1_764_979_200_000i64
    });
    let parsed: PhoneMatch = parse(value.clone()).expect("parses");
    assert_eq!(parsed.at_ms, 1_764_979_200_000);
    assert_eq!(parsed.message_id, None);
    assert_eq!(parsed.command_id, None);
    assert_eq!(serde_json::to_value(&parsed).expect("serializes"), value);
    let mut text_time = value;
    text_time["atMs"] = json!("2026-12-06T00:00:00Z");
    assert!(parse::<PhoneMatch>(text_time).is_err());
}

#[test]
fn required_permissions_are_empty_for_a_time_window_organiser() {
    let rules = rule_set(json!([{
        "id": "quiet",
        "trigger": "messageReceived",
        "conditions": [{"type": "timeWindow", "startMinute": 1320, "endMinute": 360}],
        "actions": ["archive", "pin", "markSeen"]
    }]));
    assert!(phone_rules_required_permissions(&rules).is_empty());
    assert!(phone_rules_required_permissions(&rule_set(json!([]))).is_empty());
}

#[test]
fn hold_and_refuse_need_phone_sends() {
    let hold = rule_set(json!([{
        "id": "hold",
        "trigger": "sendDispatch",
        "conditions": [{"type": "timeWindow", "startMinute": 0, "endMinute": 300}],
        "actions": ["holdSend"]
    }]));
    assert_eq!(
        phone_rules_required_permissions(&hold),
        vec![Permission::PhoneSends]
    );

    let refuse = rule_set(json!([{
        "id": "refuse",
        "trigger": "sendDispatch",
        "conditions": [{"type": "transport", "anyOf": ["rcs"]}],
        "actions": ["refuseSend"]
    }]));
    assert_eq!(
        phone_rules_required_permissions(&refuse),
        vec![Permission::PhoneSends]
    );
}

#[test]
fn address_and_body_conditions_need_messages_read_all() {
    let address = rule_set(json!([{
        "id": "bank",
        "trigger": "messageReceived",
        "conditions": [{"type": "address", "anyOf": ["My Bank"]}],
        "actions": ["archive"]
    }]));
    assert_eq!(
        phone_rules_required_permissions(&address),
        vec![Permission::MessagesReadAll]
    );

    let body = rule_set(json!([{
        "id": "statement",
        "trigger": "messageReceived",
        "conditions": [{"type": "bodyContains", "anyOf": ["statement ready"]}],
        "actions": ["pin"]
    }]));
    assert_eq!(
        phone_rules_required_permissions(&body),
        vec![Permission::MessagesReadAll]
    );
}

#[test]
fn record_match_needs_messages_read_all_even_without_content_conditions() {
    let record = rule_set(json!([{
        "id": "night",
        "trigger": "messageReceived",
        "conditions": [{"type": "timeWindow", "startMinute": 0, "endMinute": 60}],
        "actions": ["recordMatch"]
    }]));
    assert_eq!(
        phone_rules_required_permissions(&record),
        vec![Permission::MessagesReadAll]
    );
}

#[test]
fn both_extra_permissions_apply_when_both_rules_are_present() {
    let set = rule_set(json!([
        {
            "id": "hold",
            "trigger": "sendDispatch",
            "conditions": [{"type": "timeWindow", "startMinute": 0, "endMinute": 300}],
            "actions": ["holdSend"]
        },
        {
            "id": "statement",
            "trigger": "messageReceived",
            "conditions": [{"type": "bodyContains", "anyOf": ["statement ready"]}],
            "actions": ["archive"]
        }
    ]));
    assert_eq!(
        phone_rules_required_permissions(&set),
        vec![Permission::PhoneSends, Permission::MessagesReadAll]
    );
}
