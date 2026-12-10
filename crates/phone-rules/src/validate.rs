//! Structural validation of rule sets against the fixed vocabulary's limits.

use std::mem::{Discriminant, discriminant};

use crate::model::{
    Action, Condition, MINUTES_PER_DAY, Rule, RuleSet, RuleTransport, Trigger, Weekday,
};
use crate::{
    MAX_ACTIONS, MAX_ADDRESS_CHARS, MAX_ADDRESSES, MAX_CONDITIONS, MAX_HOLD_WINDOW_MINUTES,
    MAX_PHRASE_CHARS, MAX_PHRASES, MAX_RULE_SET_BYTES, MAX_RULES, MIN_PHRASE_CHARS,
};

const MAX_RULE_ID_CHARS: usize = 32;
const MAX_TRANSPORTS: usize = 3;

/// Why a rule set was refused. Variants carrying `rule` name the rule's index in the set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error("rule set has {count} rules")]
    TooManyRules { count: usize },
    #[error("serialized rule set is {bytes} bytes")]
    RuleSetTooLarge { bytes: usize },
    #[error("rule {rule} has an invalid id")]
    InvalidRuleId { rule: usize },
    #[error("rule {rule} repeats an id")]
    DuplicateRuleId { rule: usize },
    #[error("rule {rule} must have between one and four distinct actions")]
    ActionCount { rule: usize },
    #[error("rule {rule} repeats an action")]
    DuplicateAction { rule: usize },
    #[error("rule {rule} has too many conditions")]
    TooManyConditions { rule: usize },
    #[error("rule {rule} repeats a condition type")]
    DuplicateCondition { rule: usize },
    #[error("rule {rule} has no conditions")]
    NoConditions { rule: usize },
    #[error("rule {rule} uses action {action:?} on its trigger")]
    ActionNotAllowed { rule: usize, action: Action },
    #[error("rule {rule} uses a transport condition on messageReceived")]
    TransportOnMessageReceived { rule: usize },
    #[error("rule {rule} must have exactly one of holdSend or refuseSend")]
    SendActionConflict { rule: usize },
    #[error("rule {rule} holds sends but has no timeWindow condition")]
    HoldWindowRequired { rule: usize },
    #[error("rule {rule} holds sends for a window outside 1 to 300 minutes")]
    HoldWindowLength { rule: usize },
    #[error("rule {rule} address condition needs 1 to 200 entries")]
    AddressCount { rule: usize },
    #[error("rule {rule} has an address that is empty after normalization")]
    AddressEmpty { rule: usize },
    #[error("rule {rule} has an address longer than 64 characters")]
    AddressTooLong { rule: usize },
    #[error("rule {rule} bodyContains needs 1 to 16 phrases")]
    PhraseCount { rule: usize },
    #[error("rule {rule} has a phrase outside 2 to 120 characters")]
    PhraseLength { rule: usize },
    #[error("rule {rule} has a minute outside the day")]
    InvalidMinute { rule: usize },
    #[error("rule {rule} has a time window whose start equals its end")]
    EmptyWindow { rule: usize },
    #[error("rule {rule} repeats a weekday")]
    DuplicateWeekday { rule: usize },
    #[error("rule {rule} transport condition needs 1 to 3 entries")]
    TransportCount { rule: usize },
    #[error("rule {rule} repeats a transport")]
    DuplicateTransport { rule: usize },
}

/// Checks a rule set against every vocabulary limit. Returns the first failure.
pub fn validate_rule_set(set: &RuleSet) -> Result<(), RuleError> {
    if set.rules.len() > MAX_RULES {
        return Err(RuleError::TooManyRules {
            count: set.rules.len(),
        });
    }
    validate_size(set)?;
    let mut ids = std::collections::HashSet::new();
    for (index, rule) in set.rules.iter().enumerate() {
        validate_rule(index, rule)?;
        if !ids.insert(rule.id.as_str()) {
            return Err(RuleError::DuplicateRuleId { rule: index });
        }
    }
    Ok(())
}

/// Canonical form of a sender or recipient address. Letters: trimmed, lowercased,
/// whitespace dropped. Otherwise: a leading `+` (if any) plus the ASCII digits. Empty when
/// nothing comparable remains.
pub fn normalize_address(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.chars().any(|c| c.is_ascii_alphabetic()) {
        return trimmed
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
    }
    let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        String::new()
    } else if trimmed.starts_with('+') {
        format!("+{digits}")
    } else {
        digits
    }
}

fn validate_size(set: &RuleSet) -> Result<(), RuleError> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let bytes = serde_json::to_writer(&mut counter, set).map_or(usize::MAX, |()| counter.0);
    if bytes > MAX_RULE_SET_BYTES {
        return Err(RuleError::RuleSetTooLarge { bytes });
    }
    Ok(())
}

fn validate_rule(index: usize, rule: &Rule) -> Result<(), RuleError> {
    if !is_valid_rule_id(&rule.id) {
        return Err(RuleError::InvalidRuleId { rule: index });
    }
    validate_actions(index, &rule.actions)?;
    validate_condition_list(index, &rule.conditions)?;
    match rule.trigger {
        Trigger::MessageReceived => validate_message_received(index, rule)?,
        Trigger::SendDispatch => validate_send_dispatch(index, rule)?,
    }
    rule.conditions
        .iter()
        .try_for_each(|condition| validate_condition(index, condition))
}

fn is_valid_rule_id(id: &str) -> bool {
    let mut chars = id.chars();
    let starts_lowercase = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    starts_lowercase
        && id.len() <= MAX_RULE_ID_CHARS
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn validate_actions(index: usize, actions: &[Action]) -> Result<(), RuleError> {
    if actions.is_empty() || actions.len() > MAX_ACTIONS {
        return Err(RuleError::ActionCount { rule: index });
    }
    if has_duplicates(actions) {
        return Err(RuleError::DuplicateAction { rule: index });
    }
    Ok(())
}

fn validate_condition_list(index: usize, conditions: &[Condition]) -> Result<(), RuleError> {
    if conditions.is_empty() {
        return Err(RuleError::NoConditions { rule: index });
    }
    if conditions.len() > MAX_CONDITIONS {
        return Err(RuleError::TooManyConditions { rule: index });
    }
    let kinds: Vec<Discriminant<Condition>> = conditions.iter().map(discriminant).collect();
    if has_duplicates(&kinds) {
        return Err(RuleError::DuplicateCondition { rule: index });
    }
    Ok(())
}

fn validate_message_received(index: usize, rule: &Rule) -> Result<(), RuleError> {
    for &action in &rule.actions {
        if !matches!(
            action,
            Action::Archive | Action::Pin | Action::MarkSeen | Action::RecordMatch
        ) {
            return Err(RuleError::ActionNotAllowed {
                rule: index,
                action,
            });
        }
    }
    if rule
        .conditions
        .iter()
        .any(|condition| matches!(condition, Condition::Transport { .. }))
    {
        return Err(RuleError::TransportOnMessageReceived { rule: index });
    }
    Ok(())
}

fn validate_send_dispatch(index: usize, rule: &Rule) -> Result<(), RuleError> {
    for &action in &rule.actions {
        if !matches!(
            action,
            Action::HoldSend | Action::RefuseSend | Action::RecordMatch
        ) {
            return Err(RuleError::ActionNotAllowed {
                rule: index,
                action,
            });
        }
    }
    let gates = rule
        .actions
        .iter()
        .filter(|action| matches!(action, Action::HoldSend | Action::RefuseSend))
        .count();
    if gates != 1 {
        return Err(RuleError::SendActionConflict { rule: index });
    }
    if rule.actions.contains(&Action::HoldSend) {
        validate_hold_window(index, &rule.conditions)?;
    }
    Ok(())
}

fn validate_hold_window(index: usize, conditions: &[Condition]) -> Result<(), RuleError> {
    let window = conditions.iter().find_map(|condition| match condition {
        Condition::TimeWindow {
            start_minute,
            end_minute,
            ..
        } => Some((*start_minute, *end_minute)),
        _ => None,
    });
    let Some((start, end)) = window else {
        return Err(RuleError::HoldWindowRequired { rule: index });
    };
    let length = (i32::from(end) - i32::from(start)).rem_euclid(i32::from(MINUTES_PER_DAY));
    if !(1..=i32::from(MAX_HOLD_WINDOW_MINUTES)).contains(&length) {
        return Err(RuleError::HoldWindowLength { rule: index });
    }
    Ok(())
}

fn validate_condition(index: usize, condition: &Condition) -> Result<(), RuleError> {
    match condition {
        Condition::Address { any_of } => validate_addresses(index, any_of),
        Condition::BodyContains { any_of } => validate_phrases(index, any_of),
        Condition::TimeWindow {
            start_minute,
            end_minute,
            weekdays,
        } => validate_time_window(index, *start_minute, *end_minute, weekdays),
        Condition::Transport { any_of } => validate_transports(index, any_of),
    }
}

fn validate_addresses(index: usize, entries: &[String]) -> Result<(), RuleError> {
    if !(1..=MAX_ADDRESSES).contains(&entries.len()) {
        return Err(RuleError::AddressCount { rule: index });
    }
    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.chars().count() > MAX_ADDRESS_CHARS {
            return Err(RuleError::AddressTooLong { rule: index });
        }
        if normalize_address(trimmed).is_empty() {
            return Err(RuleError::AddressEmpty { rule: index });
        }
    }
    Ok(())
}

fn validate_phrases(index: usize, phrases: &[String]) -> Result<(), RuleError> {
    if !(1..=MAX_PHRASES).contains(&phrases.len()) {
        return Err(RuleError::PhraseCount { rule: index });
    }
    for phrase in phrases {
        let chars = phrase.trim().chars().count();
        if !(MIN_PHRASE_CHARS..=MAX_PHRASE_CHARS).contains(&chars) {
            return Err(RuleError::PhraseLength { rule: index });
        }
    }
    Ok(())
}

fn validate_time_window(
    index: usize,
    start: u16,
    end: u16,
    weekdays: &[Weekday],
) -> Result<(), RuleError> {
    if start >= MINUTES_PER_DAY || end >= MINUTES_PER_DAY {
        return Err(RuleError::InvalidMinute { rule: index });
    }
    if start == end {
        return Err(RuleError::EmptyWindow { rule: index });
    }
    if has_duplicates(weekdays) {
        return Err(RuleError::DuplicateWeekday { rule: index });
    }
    Ok(())
}

fn validate_transports(index: usize, transports: &[RuleTransport]) -> Result<(), RuleError> {
    if !(1..=MAX_TRANSPORTS).contains(&transports.len()) {
        return Err(RuleError::TransportCount { rule: index });
    }
    if has_duplicates(transports) {
        return Err(RuleError::DuplicateTransport { rule: index });
    }
    Ok(())
}

fn has_duplicates<T: PartialEq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .any(|(i, item)| items[..i].contains(item))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Action, Condition, Rule, RuleSet, RuleTransport, Trigger, Weekday};

    fn rule(id: &str, trigger: Trigger, conditions: Vec<Condition>, actions: Vec<Action>) -> Rule {
        Rule {
            id: id.to_owned(),
            trigger,
            conditions,
            actions,
        }
    }

    fn message(conditions: Vec<Condition>) -> Rule {
        rule(
            "rule",
            Trigger::MessageReceived,
            conditions,
            vec![Action::Archive],
        )
    }

    fn dispatch(conditions: Vec<Condition>, actions: Vec<Action>) -> Rule {
        rule("rule", Trigger::SendDispatch, conditions, actions)
    }

    fn set_of(rules: Vec<Rule>) -> RuleSet {
        RuleSet { rules }
    }

    fn window(start_minute: u16, end_minute: u16) -> Condition {
        Condition::TimeWindow {
            start_minute,
            end_minute,
            weekdays: vec![],
        }
    }

    fn addresses(entries: &[&str]) -> Condition {
        Condition::Address {
            any_of: entries.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    fn phrases(entries: &[&str]) -> Condition {
        Condition::BodyContains {
            any_of: entries.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    fn error_of(set: RuleSet) -> RuleError {
        validate_rule_set(&set).expect_err("rule set should be refused")
    }

    fn hold_rule(start: u16, end: u16) -> Rule {
        dispatch(
            vec![addresses(&["+12025550123"]), window(start, end)],
            vec![Action::HoldSend],
        )
    }

    #[test]
    fn rule_count_limit_is_enforced() {
        let rules = (0..33)
            .map(|i| message_with_id(&format!("rule-{i}")))
            .collect();
        assert_eq!(
            error_of(set_of(rules)),
            RuleError::TooManyRules { count: 33 }
        );
    }

    fn message_with_id(id: &str) -> Rule {
        rule(
            id,
            Trigger::MessageReceived,
            vec![addresses(&["a"])],
            vec![Action::Archive],
        )
    }

    #[test]
    fn duplicate_rule_ids_are_refused() {
        let set = set_of(vec![message_with_id("same"), message_with_id("same")]);
        assert_eq!(error_of(set), RuleError::DuplicateRuleId { rule: 1 });
    }

    #[test]
    fn invalid_rule_ids_are_refused_and_maximum_length_accepted() {
        let too_long = "a".repeat(33);
        for bad in ["Quiet", "1abc", "-x", "a_b", "", too_long.as_str()] {
            assert_eq!(
                error_of(set_of(vec![message_with_id(bad)])),
                RuleError::InvalidRuleId { rule: 0 },
                "id {bad:?}"
            );
        }
        let max = "a".repeat(32);
        assert!(validate_rule_set(&set_of(vec![message_with_id(&max)])).is_ok());
    }

    #[test]
    fn oversized_serialized_set_is_refused() {
        let entries = vec!["a".repeat(64); 200];
        let rules = (0..3)
            .map(|i| {
                rule(
                    &format!("big-{i}"),
                    Trigger::MessageReceived,
                    vec![Condition::Address {
                        any_of: entries.clone(),
                    }],
                    vec![Action::Archive],
                )
            })
            .collect();
        assert!(matches!(
            error_of(set_of(rules)),
            RuleError::RuleSetTooLarge { .. }
        ));
    }

    #[test]
    fn action_count_is_between_one_and_four() {
        assert_eq!(
            error_of(set_of(vec![message_with_actions(vec![])])),
            RuleError::ActionCount { rule: 0 }
        );
        let five = vec![
            Action::Archive,
            Action::Pin,
            Action::MarkSeen,
            Action::RecordMatch,
            Action::Archive,
        ];
        assert_eq!(
            error_of(set_of(vec![message_with_actions(five)])),
            RuleError::ActionCount { rule: 0 }
        );
    }

    fn message_with_actions(actions: Vec<Action>) -> Rule {
        rule(
            "rule",
            Trigger::MessageReceived,
            vec![addresses(&["a"])],
            actions,
        )
    }

    #[test]
    fn duplicate_actions_are_refused() {
        let set = set_of(vec![message_with_actions(vec![
            Action::Archive,
            Action::Archive,
        ])]);
        assert_eq!(error_of(set), RuleError::DuplicateAction { rule: 0 });
    }

    #[test]
    fn condition_count_is_at_most_four() {
        let five = vec![addresses(&["a"]); 5];
        assert_eq!(
            error_of(set_of(vec![message(five)])),
            RuleError::TooManyConditions { rule: 0 }
        );
    }

    #[test]
    fn two_conditions_of_one_type_are_refused() {
        let set = set_of(vec![message(vec![addresses(&["a"]), addresses(&["b"])])]);
        assert_eq!(error_of(set), RuleError::DuplicateCondition { rule: 0 });
    }

    #[test]
    fn rule_without_conditions_is_refused() {
        assert_eq!(
            error_of(set_of(vec![message(vec![])])),
            RuleError::NoConditions { rule: 0 }
        );
    }

    #[test]
    fn archive_on_send_dispatch_is_refused() {
        let set = set_of(vec![dispatch(
            vec![addresses(&["a"])],
            vec![Action::Archive, Action::RefuseSend],
        )]);
        assert_eq!(
            error_of(set),
            RuleError::ActionNotAllowed {
                rule: 0,
                action: Action::Archive
            }
        );
    }

    #[test]
    fn hold_send_on_message_received_is_refused() {
        let set = set_of(vec![rule(
            "rule",
            Trigger::MessageReceived,
            vec![addresses(&["a"]), window(600, 660)],
            vec![Action::HoldSend],
        )]);
        assert_eq!(
            error_of(set),
            RuleError::ActionNotAllowed {
                rule: 0,
                action: Action::HoldSend
            }
        );
    }

    #[test]
    fn transport_on_message_received_is_refused() {
        let set = set_of(vec![message(vec![Condition::Transport {
            any_of: vec![RuleTransport::Sms],
        }])]);
        assert_eq!(
            error_of(set),
            RuleError::TransportOnMessageReceived { rule: 0 }
        );
    }

    #[test]
    fn transport_on_send_dispatch_is_accepted() {
        let set = set_of(vec![dispatch(
            vec![Condition::Transport {
                any_of: vec![RuleTransport::Rcs],
            }],
            vec![Action::RefuseSend],
        )]);
        assert!(validate_rule_set(&set).is_ok());
    }

    #[test]
    fn send_dispatch_needs_exactly_one_gate() {
        let neither = set_of(vec![dispatch(
            vec![addresses(&["a"])],
            vec![Action::RecordMatch],
        )]);
        assert_eq!(error_of(neither), RuleError::SendActionConflict { rule: 0 });
        let both = set_of(vec![dispatch(
            vec![addresses(&["a"]), window(600, 660)],
            vec![Action::HoldSend, Action::RefuseSend],
        )]);
        assert_eq!(error_of(both), RuleError::SendActionConflict { rule: 0 });
    }

    #[test]
    fn hold_send_requires_a_time_window() {
        let set = set_of(vec![dispatch(
            vec![addresses(&["a"])],
            vec![Action::HoldSend],
        )]);
        assert_eq!(error_of(set), RuleError::HoldWindowRequired { rule: 0 });
    }

    #[test]
    fn hold_window_longer_than_limit_is_refused_plain_and_wrapping() {
        assert_eq!(
            error_of(set_of(vec![hold_rule(0, 301)])),
            RuleError::HoldWindowLength { rule: 0 }
        );
        assert_eq!(
            error_of(set_of(vec![hold_rule(1200, 61)])),
            RuleError::HoldWindowLength { rule: 0 }
        );
    }

    #[test]
    fn hold_window_at_limit_is_accepted_plain_and_wrapping() {
        assert!(validate_rule_set(&set_of(vec![hold_rule(0, 300)])).is_ok());
        assert!(validate_rule_set(&set_of(vec![hold_rule(1200, 60)])).is_ok());
    }

    #[test]
    fn address_entry_count_is_between_one_and_two_hundred() {
        let none = set_of(vec![message(vec![addresses(&[])])]);
        assert_eq!(error_of(none), RuleError::AddressCount { rule: 0 });
        let many = vec!["a"; 201];
        assert_eq!(
            error_of(set_of(vec![message(vec![addresses(&many)])])),
            RuleError::AddressCount { rule: 0 }
        );
    }

    #[test]
    fn address_that_normalizes_to_empty_is_refused() {
        let set = set_of(vec![message(vec![addresses(&["  ()-  "])])]);
        assert_eq!(error_of(set), RuleError::AddressEmpty { rule: 0 });
    }

    #[test]
    fn address_longer_than_sixty_four_chars_is_refused() {
        let set = set_of(vec![message(vec![addresses(&["a".repeat(65).as_str()])])]);
        assert_eq!(error_of(set), RuleError::AddressTooLong { rule: 0 });
    }

    #[test]
    fn phrase_count_is_between_one_and_sixteen() {
        assert_eq!(
            error_of(set_of(vec![message(vec![phrases(&[])])])),
            RuleError::PhraseCount { rule: 0 }
        );
        let seventeen = vec!["ab"; 17];
        assert_eq!(
            error_of(set_of(vec![message(vec![phrases(&seventeen)])])),
            RuleError::PhraseCount { rule: 0 }
        );
    }

    #[test]
    fn phrase_length_is_between_two_and_one_twenty() {
        let one_char = set_of(vec![message(vec![phrases(&["a"])])]);
        assert_eq!(error_of(one_char), RuleError::PhraseLength { rule: 0 });
        let too_long = "b".repeat(121);
        let long = set_of(vec![message(vec![phrases(&[too_long.as_str()])])]);
        assert_eq!(error_of(long), RuleError::PhraseLength { rule: 0 });
    }

    #[test]
    fn phrase_length_is_measured_after_trimming() {
        let padded = set_of(vec![message(vec![phrases(&["   a   "])])]);
        assert_eq!(error_of(padded), RuleError::PhraseLength { rule: 0 });
    }

    #[test]
    fn window_minute_must_be_inside_the_day() {
        let set = set_of(vec![message(vec![window(0, 1440)])]);
        assert_eq!(error_of(set), RuleError::InvalidMinute { rule: 0 });
    }

    #[test]
    fn window_start_must_differ_from_end() {
        let set = set_of(vec![message(vec![window(600, 600)])]);
        assert_eq!(error_of(set), RuleError::EmptyWindow { rule: 0 });
    }

    #[test]
    fn weekdays_must_be_unique() {
        let set = set_of(vec![message(vec![Condition::TimeWindow {
            start_minute: 600,
            end_minute: 660,
            weekdays: vec![Weekday::Mon, Weekday::Mon],
        }])]);
        assert_eq!(error_of(set), RuleError::DuplicateWeekday { rule: 0 });
    }

    #[test]
    fn transport_entry_count_is_between_one_and_three() {
        let none = set_of(vec![dispatch(
            vec![Condition::Transport { any_of: vec![] }],
            vec![Action::RefuseSend],
        )]);
        assert_eq!(error_of(none), RuleError::TransportCount { rule: 0 });
        let four = set_of(vec![dispatch(
            vec![Condition::Transport {
                any_of: vec![
                    RuleTransport::Sms,
                    RuleTransport::Mms,
                    RuleTransport::Rcs,
                    RuleTransport::Sms,
                ],
            }],
            vec![Action::RefuseSend],
        )]);
        assert_eq!(error_of(four), RuleError::TransportCount { rule: 0 });
    }

    #[test]
    fn transport_entries_must_be_unique() {
        let set = set_of(vec![dispatch(
            vec![Condition::Transport {
                any_of: vec![RuleTransport::Sms, RuleTransport::Sms],
            }],
            vec![Action::RefuseSend],
        )]);
        assert_eq!(error_of(set), RuleError::DuplicateTransport { rule: 0 });
    }

    #[test]
    fn boundary_values_are_accepted() {
        let all_addresses = vec!["a"; 200];
        let mut all_phrases = vec!["ab".to_owned(), "c".repeat(120)];
        all_phrases.extend(std::iter::repeat_n("xy".to_owned(), 14));
        let week = vec![
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
        ];
        let set = set_of(vec![
            rule(
                "a",
                Trigger::MessageReceived,
                vec![
                    addresses(&all_addresses),
                    Condition::BodyContains {
                        any_of: all_phrases,
                    },
                    Condition::TimeWindow {
                        start_minute: 0,
                        end_minute: 1439,
                        weekdays: week,
                    },
                ],
                vec![Action::Archive],
            ),
            rule(
                "b",
                Trigger::SendDispatch,
                vec![
                    Condition::Transport {
                        any_of: vec![RuleTransport::Sms, RuleTransport::Mms, RuleTransport::Rcs],
                    },
                    window(1200, 60),
                ],
                vec![Action::HoldSend],
            ),
            rule(
                "c",
                Trigger::SendDispatch,
                vec![addresses(&["x"])],
                vec![Action::RefuseSend],
            ),
        ]);
        assert_eq!(validate_rule_set(&set), Ok(()));
    }

    #[test]
    fn normalize_address_matches_the_documented_forms() {
        assert_eq!(normalize_address(" +1 (202) 555-0123 "), "+12025550123");
        assert_eq!(normalize_address("VERIZON "), "verizon");
        assert_eq!(normalize_address("My Bank"), "mybank");
        assert_eq!(normalize_address("72975"), "72975");
        assert_eq!(normalize_address("  ()-  "), "");
    }
}
