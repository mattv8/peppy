//! Pure evaluation of one rule against one message's facts and the phone's facts.

use crate::MATCH_BODY_CHARS;
use crate::model::{Condition, MINUTES_PER_DAY, Rule, RuleTransport, Trigger, Weekday};
use crate::validate::normalize_address;

const MS_PER_MINUTE: i64 = 60_000;
/// Shortest digit run that can match a number written with or without its country code.
const MIN_SUFFIX_DIGITS: usize = 10;
const WEEK: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

/// Wall-clock position on the phone: minute of the day and the day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub minute_of_day: u16,
    pub weekday: Weekday,
}

/// Facts about the phone. `None` means unknown, and an unknown fact never matches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhoneFacts {
    pub local_time: Option<LocalTime>,
}

/// Facts about one message or one outgoing dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageFacts<'a> {
    pub trigger: Trigger,
    /// The sender for `MessageReceived`; every recipient for `SendDispatch`.
    pub addresses: &'a [&'a str],
    pub body: &'a str,
    pub transport: RuleTransport,
}

/// Local wall time for an epoch-millisecond instant and a UTC offset in minutes.
/// 1970-01-01 was a Thursday. Negative instants and offsets must not panic.
pub fn local_time(now_ms: i64, utc_offset_minutes: i32) -> LocalTime {
    let local_minutes = now_ms.div_euclid(MS_PER_MINUTE) + i64::from(utc_offset_minutes);
    let minute_of_day = local_minutes.rem_euclid(i64::from(MINUTES_PER_DAY)) as u16;
    let epoch_day = local_minutes.div_euclid(i64::from(MINUTES_PER_DAY));
    LocalTime {
        minute_of_day,
        weekday: weekday_of_epoch_day(epoch_day),
    }
}

/// True when the rule's trigger equals the fact's trigger and every condition holds.
/// Assumes a validated rule; never panics on an unvalidated one.
pub fn rule_matches(rule: &Rule, message: &MessageFacts<'_>, phone: &PhoneFacts) -> bool {
    rule.trigger == message.trigger
        && rule
            .conditions
            .iter()
            .all(|condition| condition_holds(condition, message, phone))
}

fn weekday_of_epoch_day(day: i64) -> Weekday {
    // 1970-01-01 is a Thursday, index 3 counting from Monday.
    let index = (day + 3).rem_euclid(7) as usize;
    WEEK[index]
}

fn condition_holds(condition: &Condition, message: &MessageFacts<'_>, phone: &PhoneFacts) -> bool {
    match condition {
        Condition::Address { any_of } => address_holds(any_of, message.addresses),
        Condition::BodyContains { any_of } => body_holds(any_of, message.body),
        Condition::TimeWindow {
            start_minute,
            end_minute,
            weekdays,
        } => phone
            .local_time
            .is_some_and(|now| window_holds(*start_minute, *end_minute, weekdays, now)),
        Condition::Transport { any_of } => any_of.contains(&message.transport),
    }
}

fn address_holds(entries: &[String], addresses: &[&str]) -> bool {
    if entries.is_empty() || addresses.is_empty() {
        return false;
    }
    let wanted: Vec<String> = entries
        .iter()
        .map(|entry| normalize_address(entry))
        .collect();
    let actual: Vec<String> = addresses
        .iter()
        .map(|address| normalize_address(address))
        .collect();
    wanted
        .iter()
        .any(|entry| actual.iter().any(|address| addresses_match(entry, address)))
}

/// Compares two normalized addresses. Digit forms also match across a missing `+` when the
/// shorter number has at least ten digits and the longer one ends with it.
fn addresses_match(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    if a.starts_with('+') == b.starts_with('+') {
        return false;
    }
    let a_digits = a.trim_start_matches('+');
    let b_digits = b.trim_start_matches('+');
    if !is_digit_run(a_digits) || !is_digit_run(b_digits) {
        return false;
    }
    let (shorter, longer) = if a_digits.len() <= b_digits.len() {
        (a_digits, b_digits)
    } else {
        (b_digits, a_digits)
    };
    shorter.len() >= MIN_SUFFIX_DIGITS && longer.ends_with(shorter)
}

fn is_digit_run(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn body_holds(phrases: &[String], body: &str) -> bool {
    if phrases.is_empty() || body.is_empty() {
        return false;
    }
    let searchable = body
        .chars()
        .take(MATCH_BODY_CHARS)
        .collect::<String>()
        .to_lowercase();
    phrases
        .iter()
        .map(|phrase| phrase.trim().to_lowercase())
        .filter(|phrase| !phrase.is_empty())
        .any(|phrase| searchable.contains(&phrase))
}

/// `start <= now < end`, wrapping past midnight when `start > end`. A wrapped window's
/// weekday is the day it started: after midnight that is the previous day.
fn window_holds(start: u16, end: u16, weekdays: &[Weekday], now: LocalTime) -> bool {
    if start == end {
        return false;
    }
    let minute = now.minute_of_day;
    let wraps = start > end;
    let inside = if wraps {
        minute >= start || minute < end
    } else {
        (start..end).contains(&minute)
    };
    let started_on = if wraps && minute < end {
        previous_day(now.weekday)
    } else {
        now.weekday
    };
    inside && (weekdays.is_empty() || weekdays.contains(&started_on))
}

fn previous_day(day: Weekday) -> Weekday {
    match day {
        Weekday::Mon => Weekday::Sun,
        Weekday::Tue => Weekday::Mon,
        Weekday::Wed => Weekday::Tue,
        Weekday::Thu => Weekday::Wed,
        Weekday::Fri => Weekday::Thu,
        Weekday::Sat => Weekday::Fri,
        Weekday::Sun => Weekday::Sat,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Action, Condition, Rule, RuleTransport, Trigger, Weekday};

    fn rule(trigger: Trigger, conditions: Vec<Condition>) -> Rule {
        Rule {
            id: "rule".into(),
            trigger,
            conditions,
            actions: vec![Action::Archive],
        }
    }

    fn address_rule(entries: &[&str]) -> Rule {
        rule(
            Trigger::MessageReceived,
            vec![Condition::Address {
                any_of: entries.iter().map(|e| (*e).to_owned()).collect(),
            }],
        )
    }

    fn body_rule(phrases: &[&str]) -> Rule {
        rule(
            Trigger::MessageReceived,
            vec![Condition::BodyContains {
                any_of: phrases.iter().map(|p| (*p).to_owned()).collect(),
            }],
        )
    }

    fn window_rule(start_minute: u16, end_minute: u16, weekdays: Vec<Weekday>) -> Rule {
        rule(
            Trigger::MessageReceived,
            vec![Condition::TimeWindow {
                start_minute,
                end_minute,
                weekdays,
            }],
        )
    }

    fn incoming<'a>(addresses: &'a [&'a str], body: &'a str) -> MessageFacts<'a> {
        MessageFacts {
            trigger: Trigger::MessageReceived,
            addresses,
            body,
            transport: RuleTransport::Sms,
        }
    }

    fn at(weekday: Weekday, minute_of_day: u16) -> PhoneFacts {
        PhoneFacts {
            local_time: Some(LocalTime {
                minute_of_day,
                weekday,
            }),
        }
    }

    fn holds_from(rule: &Rule, addresses: &[&str], body: &str) -> bool {
        rule_matches(rule, &incoming(addresses, body), &PhoneFacts::default())
    }

    fn holds_at(rule: &Rule, weekday: Weekday, minute: u16) -> bool {
        rule_matches(rule, &incoming(&[], ""), &at(weekday, minute))
    }

    #[test]
    fn plus_number_matches_national_and_international_forms() {
        let rule = address_rule(&["+12025550123"]);
        for sender in ["2025550123", "12025550123", "+12025550123"] {
            assert!(holds_from(&rule, &[sender], ""), "sender {sender}");
        }
    }

    #[test]
    fn short_local_number_does_not_match_a_full_international_number() {
        let rule = address_rule(&["5550123"]);
        assert!(!holds_from(&rule, &["+12025550123"], ""));
    }

    #[test]
    fn different_digit_runs_do_not_match_without_plus_difference() {
        let rule = address_rule(&["2025550123"]);
        assert!(!holds_from(&rule, &["12025550123"], ""));
    }

    #[test]
    fn alphanumeric_sender_matches_case_insensitively() {
        let rule = address_rule(&["VERIZON "]);
        assert!(holds_from(&rule, &["Verizon"], ""));
        assert!(holds_from(&rule, &["  verizon"], ""));
        assert!(!holds_from(&rule, &["verizonx"], ""));
    }

    #[test]
    fn empty_sender_list_never_matches_an_address_condition() {
        let rule = address_rule(&["verizon"]);
        assert!(!holds_from(&rule, &[], ""));
    }

    #[test]
    fn body_match_is_case_insensitive() {
        let rule = body_rule(&["STATEMENT Ready"]);
        assert!(holds_from(&rule, &[], "your STATEMENT ready now"));
    }

    #[test]
    fn body_match_handles_non_ascii_case() {
        let rule = body_rule(&["CAFÉ"]);
        assert!(holds_from(&rule, &[], "un café ouvert"));
        let greek = body_rule(&["ΑΘΉΝΑ"]);
        assert!(holds_from(&greek, &[], "αθήνα"));
    }

    #[test]
    fn body_match_reads_only_the_first_four_thousand_chars() {
        let rule = body_rule(&["needle"]);
        let inside = format!("{}needle", "a".repeat(3994));
        assert_eq!(inside.chars().count(), 4000);
        assert!(holds_from(&rule, &[], &inside));
        let straddling = format!("{}needle", "a".repeat(3995));
        assert!(!holds_from(&rule, &[], &straddling));
    }

    #[test]
    fn body_bound_counts_characters_not_bytes() {
        let rule = body_rule(&["xyz"]);
        let accented = format!("{}xyz", "é".repeat(4000));
        assert!(!holds_from(&rule, &[], &accented));
        let just_inside = format!("{}xyz", "é".repeat(3997));
        assert!(holds_from(&rule, &[], &just_inside));
    }

    #[test]
    fn plain_window_is_start_inclusive_end_exclusive() {
        let rule = window_rule(540, 600, vec![]);
        assert!(holds_at(&rule, Weekday::Mon, 540));
        assert!(holds_at(&rule, Weekday::Mon, 599));
        assert!(!holds_at(&rule, Weekday::Mon, 600));
        assert!(!holds_at(&rule, Weekday::Mon, 539));
    }

    #[test]
    fn wrapping_window_covers_both_sides_of_midnight() {
        let rule = window_rule(1320, 180, vec![]);
        assert!(holds_at(&rule, Weekday::Wed, 1320));
        assert!(holds_at(&rule, Weekday::Wed, 1439));
        assert!(holds_at(&rule, Weekday::Wed, 0));
        assert!(holds_at(&rule, Weekday::Wed, 179));
        assert!(!holds_at(&rule, Weekday::Wed, 180));
        assert!(!holds_at(&rule, Weekday::Wed, 1319));
    }

    #[test]
    fn weekday_filter_applies_to_the_day_the_window_started() {
        let monday_only = window_rule(1320, 180, vec![Weekday::Mon]);
        assert!(holds_at(&monday_only, Weekday::Tue, 60));
        assert!(!holds_at(&monday_only, Weekday::Tue, 1400));
        assert!(holds_at(&monday_only, Weekday::Mon, 1400));
        let tuesday_only = window_rule(1320, 180, vec![Weekday::Tue]);
        assert!(!holds_at(&tuesday_only, Weekday::Tue, 60));
        assert!(holds_at(&tuesday_only, Weekday::Tue, 1400));
    }

    #[test]
    fn plain_window_weekday_filter_uses_the_current_day() {
        let rule = window_rule(540, 600, vec![Weekday::Mon]);
        assert!(holds_at(&rule, Weekday::Mon, 560));
        assert!(!holds_at(&rule, Weekday::Tue, 560));
    }

    #[test]
    fn local_time_applies_a_positive_offset() {
        let t = local_time(0, 600);
        assert_eq!(t.minute_of_day, 600);
        assert_eq!(t.weekday, Weekday::Thu);
    }

    #[test]
    fn local_time_applies_a_negative_offset_across_midnight() {
        let t = local_time(0, -300);
        assert_eq!(t.minute_of_day, 1140);
        assert_eq!(t.weekday, Weekday::Wed);
    }

    #[test]
    fn local_time_handles_a_negative_instant() {
        let t = local_time(-60_000, 0);
        assert_eq!(t.minute_of_day, 1439);
        assert_eq!(t.weekday, Weekday::Wed);
    }

    #[test]
    fn unknown_local_time_never_matches_a_time_window() {
        let rule = window_rule(0, 1439, vec![]);
        assert!(!rule_matches(
            &rule,
            &incoming(&[], ""),
            &PhoneFacts::default()
        ));
    }

    #[test]
    fn rule_only_matches_facts_with_its_trigger() {
        let message_rule = address_rule(&["a"]);
        let dispatch = MessageFacts {
            trigger: Trigger::SendDispatch,
            addresses: &["a"],
            body: "",
            transport: RuleTransport::Sms,
        };
        assert!(!rule_matches(
            &message_rule,
            &dispatch,
            &PhoneFacts::default()
        ));
        let send_rule = rule(
            Trigger::SendDispatch,
            vec![Condition::Address {
                any_of: vec!["a".into()],
            }],
        );
        assert!(rule_matches(&send_rule, &dispatch, &PhoneFacts::default()));
        assert!(!rule_matches(
            &send_rule,
            &incoming(&["a"], ""),
            &PhoneFacts::default()
        ));
    }

    #[test]
    fn transport_condition_matches_the_facts_transport_on_send_dispatch() {
        let rule = rule(
            Trigger::SendDispatch,
            vec![Condition::Transport {
                any_of: vec![RuleTransport::Mms],
            }],
        );
        let mms = MessageFacts {
            trigger: Trigger::SendDispatch,
            addresses: &["+12025550123"],
            body: "",
            transport: RuleTransport::Mms,
        };
        assert!(rule_matches(&rule, &mms, &PhoneFacts::default()));
        let sms = MessageFacts {
            transport: RuleTransport::Sms,
            ..mms
        };
        assert!(!rule_matches(&rule, &sms, &PhoneFacts::default()));
    }

    #[test]
    fn every_condition_must_hold() {
        let mut both = rule(
            Trigger::SendDispatch,
            vec![
                Condition::BodyContains {
                    any_of: vec!["code".into()],
                },
                Condition::Transport {
                    any_of: vec![RuleTransport::Rcs],
                },
            ],
        );
        both.actions = vec![Action::RefuseSend];
        assert!(
            crate::validate::validate_rule_set(&crate::model::RuleSet {
                rules: vec![both.clone()],
            })
            .is_ok()
        );
        let sms = MessageFacts {
            trigger: Trigger::SendDispatch,
            ..incoming(&[], "code here")
        };
        assert!(!rule_matches(&both, &sms, &PhoneFacts::default()));
        let rcs = MessageFacts {
            transport: RuleTransport::Rcs,
            ..sms
        };
        assert!(rule_matches(&both, &rcs, &PhoneFacts::default()));
        let wrong_body = MessageFacts {
            body: "hello",
            ..rcs
        };
        assert!(!rule_matches(&both, &wrong_body, &PhoneFacts::default()));
    }

    #[test]
    fn unvalidated_rules_do_not_panic() {
        let empty_phrase = body_rule(&["   "]);
        assert!(!holds_from(&empty_phrase, &[], "anything"));
        let odd_window = window_rule(1440, 0, vec![]);
        let _ = holds_at(&odd_window, Weekday::Mon, 0);
        let equal = window_rule(600, 600, vec![]);
        assert!(!holds_at(&equal, Weekday::Mon, 600));
    }
}
