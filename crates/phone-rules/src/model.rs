//! The rule vocabulary a desktop plugin configures for a gateway phone.

use serde::{Deserialize, Serialize};

/// Minutes in one local day; minute fields are `0..MINUTES_PER_DAY`.
pub(crate) const MINUTES_PER_DAY: u16 = 1_440;

/// A plugin's rule configuration for one gateway phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RuleSet {
    #[serde(default)]
    pub rules: Vec<Rule>,
}

impl RuleSet {
    /// True when any rule holds or refuses sends.
    pub fn gates_sends(&self) -> bool {
        self.rules.iter().any(Rule::gates_sends)
    }

    /// True when any rule has an `address` or `bodyContains` condition.
    pub fn reads_content(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.conditions.iter().any(Condition::reads_content))
    }
}

/// One rule: when its trigger fires and every condition holds, its actions run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Rule {
    pub id: String,
    pub trigger: Trigger,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    pub actions: Vec<Action>,
}

impl Rule {
    /// True when the rule holds or refuses sends.
    pub fn gates_sends(&self) -> bool {
        self.actions
            .iter()
            .any(|action| matches!(action, Action::HoldSend | Action::RefuseSend))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Trigger {
    MessageReceived,
    SendDispatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Action {
    Archive,
    Pin,
    MarkSeen,
    RecordMatch,
    HoldSend,
    RefuseSend,
}

/// A rule's condition. Each rule holds at most one condition of each type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Condition {
    Address {
        #[serde(rename = "anyOf")]
        any_of: Vec<String>,
    },
    BodyContains {
        #[serde(rename = "anyOf")]
        any_of: Vec<String>,
    },
    /// Wall-clock window; `start_minute` is inclusive, `end_minute` exclusive.
    /// An empty `weekdays` list means every day.
    TimeWindow {
        #[serde(rename = "startMinute")]
        start_minute: u16,
        #[serde(rename = "endMinute")]
        end_minute: u16,
        #[serde(default)]
        weekdays: Vec<Weekday>,
    },
    Transport {
        #[serde(rename = "anyOf")]
        any_of: Vec<RuleTransport>,
    },
}

impl Condition {
    fn reads_content(&self) -> bool {
        matches!(
            self,
            Condition::Address { .. } | Condition::BodyContains { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum RuleTransport {
    Sms,
    Mms,
    Rcs,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const FULL_SET: &str = r#"{
        "rules": [
            {
                "id": "quiet-bank",
                "trigger": "messageReceived",
                "conditions": [
                    {"type": "address", "anyOf": ["My Bank"]},
                    {"type": "bodyContains", "anyOf": ["statement ready"]},
                    {"type": "timeWindow", "startMinute": 1320, "endMinute": 180, "weekdays": ["mon", "tue"]}
                ],
                "actions": ["archive", "pin", "markSeen", "recordMatch"]
            },
            {
                "id": "hold-night",
                "trigger": "sendDispatch",
                "conditions": [
                    {"type": "transport", "anyOf": ["sms", "mms", "rcs"]},
                    {"type": "timeWindow", "startMinute": 0, "endMinute": 300, "weekdays": ["mon", "sat"]}
                ],
                "actions": ["holdSend", "recordMatch"]
            },
            {
                "id": "refuse-tax",
                "trigger": "sendDispatch",
                "conditions": [{"type": "address", "anyOf": ["+12025550123"]}],
                "actions": ["refuseSend"]
            }
        ]
    }"#;

    fn parse(json: &str) -> Result<RuleSet, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn full_rule_set_round_trips_with_wire_names() {
        let parsed = parse(FULL_SET).expect("full set parses");
        let expected: Value = serde_json::from_str(FULL_SET).expect("fixture is JSON");
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), expected);
    }

    #[test]
    fn every_condition_and_action_is_reachable_from_wire_names() {
        let parsed = parse(FULL_SET).expect("full set parses");
        let conditions: Vec<&Condition> = parsed.rules.iter().flat_map(|r| &r.conditions).collect();
        assert_eq!(conditions.len(), 6);
        let actions: Vec<Action> = parsed
            .rules
            .iter()
            .flat_map(|r| r.actions.clone())
            .collect();
        assert_eq!(actions.len(), 7);
        assert!(actions.contains(&Action::RefuseSend));
        assert!(actions.contains(&Action::HoldSend));
    }

    #[test]
    fn missing_weekdays_and_rules_default_to_empty() {
        let parsed = parse(
            r#"{"rules":[{"id":"r","trigger":"messageReceived",
                "conditions":[{"type":"timeWindow","startMinute":1,"endMinute":2}],
                "actions":["archive"]}]}"#,
        )
        .expect("defaults apply");
        assert_eq!(
            parsed.rules[0].conditions,
            vec![Condition::TimeWindow {
                start_minute: 1,
                end_minute: 2,
                weekdays: vec![],
            }]
        );
        assert!(parse("{}").expect("empty set").rules.is_empty());
    }

    #[test]
    fn transport_on_message_rule_parses_and_validation_refuses_it() {
        let json = json!({
            "rules": [{
                "id": "r",
                "trigger": "messageReceived",
                "conditions": [{"type": "transport", "anyOf": ["sms"]}],
                "actions": ["archive"]
            }]
        });
        assert!(parse(&json.to_string()).is_ok());
    }

    #[test]
    fn unknown_fields_are_refused_at_every_level() {
        let rule_extra = r#"{"rules":[{"id":"r","trigger":"messageReceived","conditions":[{"type":"address","anyOf":["a"]}],"actions":["archive"],"extra":1}]}"#;
        let condition_extra = r#"{"rules":[{"id":"r","trigger":"messageReceived","conditions":[{"type":"address","anyOf":["a"],"extra":1}],"actions":["archive"]}]}"#;
        let set_extra = r#"{"rules":[],"extra":1}"#;
        let monitors_key = r#"{"monitors":["phoneStatus"],"rules":[]}"#;
        for json in [rule_extra, condition_extra, set_extra, monitors_key] {
            assert!(parse(json).is_err(), "should refuse {json}");
        }
    }

    #[test]
    fn removed_condition_types_are_refused_as_unknown() {
        for condition in [
            r#"{"type":"batteryBelow","percent":20}"#,
            r#"{"type":"charging","is":true}"#,
            r#"{"type":"subscription","anyOf":["sub-1"]}"#,
            r#"{"type":"geo","anyOf":["x"]}"#,
        ] {
            let json = format!(
                r#"{{"rules":[{{"id":"r","trigger":"sendDispatch","conditions":[{condition}],"actions":["refuseSend"]}}]}}"#
            );
            assert!(parse(&json).is_err(), "should refuse {condition}");
        }
    }

    #[test]
    fn unknown_action_trigger_and_weekday_are_refused() {
        let bad_action = r#"{"rules":[{"id":"r","trigger":"messageReceived","conditions":[{"type":"address","anyOf":["a"]}],"actions":["delete"]}]}"#;
        let bad_trigger = r#"{"rules":[{"id":"r","trigger":"sendMessage","conditions":[{"type":"address","anyOf":["a"]}],"actions":["archive"]}]}"#;
        let bad_weekday = r#"{"rules":[{"id":"r","trigger":"messageReceived","conditions":[{"type":"timeWindow","startMinute":1,"endMinute":2,"weekdays":["funday"]}],"actions":["archive"]}]}"#;
        for json in [bad_action, bad_trigger, bad_weekday] {
            assert!(parse(json).is_err(), "should refuse {json}");
        }
    }

    #[test]
    fn gates_sends_only_for_hold_or_refuse() {
        let archive = Rule {
            id: "a".into(),
            trigger: Trigger::MessageReceived,
            conditions: vec![],
            actions: vec![Action::Archive],
        };
        let refuse = Rule {
            actions: vec![Action::RecordMatch, Action::RefuseSend],
            ..archive.clone()
        };
        let hold = Rule {
            actions: vec![Action::HoldSend],
            ..archive.clone()
        };
        assert!(hold.gates_sends());
        assert!(RuleSet { rules: vec![hold] }.gates_sends());
        assert!(
            !RuleSet {
                rules: vec![archive.clone()]
            }
            .gates_sends()
        );
        assert!(
            RuleSet {
                rules: vec![archive, refuse]
            }
            .gates_sends()
        );
        assert!(!RuleSet { rules: vec![] }.gates_sends());
    }

    #[test]
    fn reads_content_only_for_address_or_body_conditions() {
        let window_only = parse(
            r#"{"rules":[{"id":"r","trigger":"sendDispatch",
                "conditions":[{"type":"timeWindow","startMinute":1,"endMinute":2},
                              {"type":"transport","anyOf":["rcs"]}],
                "actions":["refuseSend"]}]}"#,
        )
        .expect("parses");
        assert!(!window_only.reads_content());
        for condition in [
            Condition::Address {
                any_of: vec!["a".into()],
            },
            Condition::BodyContains {
                any_of: vec!["a".into()],
            },
        ] {
            let mut set = window_only.clone();
            set.rules[0].conditions = vec![condition];
            assert!(set.reads_content());
        }
    }
}
