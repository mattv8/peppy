use peppy_plugin_api::{
    Permission, PhoneMatchesPageArgs, PhoneRulesClearArgs, PhoneRulesGetArgs, PhoneRulesSetArgs,
    RuleSet, phone_rules_required_permissions,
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
fn phone_rule_request_args_refuse_unknown_fields() {
    assert!(parse::<PhoneRulesGetArgs>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());
    assert!(parse::<PhoneRulesClearArgs>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());
    assert!(
        parse::<PhoneRulesSetArgs>(json!({"gatewayId": "gw-1", "rules": [], "extra": 1})).is_err()
    );
    assert!(parse::<PhoneMatchesPageArgs>(json!({"gatewayId": "gw-1", "extra": 1})).is_err());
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
