//! Phone rules: a held send that a later rule revision refuses publishes its refusal to the
//! match feed. Regression for the bug where the outcome-free match id made the held record's id
//! collide with the later refused record's id, so `publish_match` silently dropped the refusal and
//! the plugin-visible feed permanently showed the command as `held`.
//!
//! Same harness as `phone_rules_sends.rs`.
mod common;

use common::*;
use peppy_client_core::{ConversationId, SendState};
use serde_json::{Value, json};
use tempfile::TempDir;

const PLUGIN: &str = "dev.peppy.rules";
const NAME: &str = "Rules";
const MINUTES_PER_DAY: u64 = 1_440;

struct Fixture {
    _dir: TempDir,
    gateway_cfg: ClientConfig,
    gateway: Client,
    desktop: Client,
    server: Server,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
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
        gateway_cfg,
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

/// The desktop's view of its rule's match feed, as `(rule_id, outcomes)` pairs in newest-first
/// order, which is the order `phone_rule_matches` returns.
fn matches_outcomes(f: &Fixture) -> Vec<(String, Vec<String>)> {
    f.desktop
        .phone_rule_matches(f.gateway_cfg.device_id, PLUGIN, None, 100)
        .unwrap()
        .into_iter()
        .map(|m| (m.rule_id, m.outcomes))
        .collect()
}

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

fn hold_rule(at_ms: i64) -> Value {
    let (start, end) = window_around(minute_at(at_ms, 0));
    json!({"rules": [{
        "id": "r1",
        "trigger": "sendDispatch",
        "conditions": [{"type": "timeWindow", "startMinute": start, "endMinute": end, "weekdays": []}],
        "actions": ["holdSend", "recordMatch"]
    }]})
}

fn refuse_rule() -> Value {
    json!({"rules": [{
        "id": "r1",
        "trigger": "sendDispatch",
        "conditions": [{"type": "address", "anyOf": [ADDRESS]}],
        "actions": ["refuseSend", "recordMatch"]
    }]})
}

#[test]
fn a_held_to_refused_flip_publishes_the_refusal_alongside_the_held_record() {
    let mut f = fixture();
    let now = now_ms();
    write_rules(&mut f, hold_rule(now), now);
    let conversation = ConversationId::new();
    f.desktop
        .queue_send(
            sms(conversation, "held by rule then refused by revision"),
            route(&f.gateway_cfg),
        )
        .unwrap();
    f.server.upload(&f.desktop);
    f.server.sync(&f.gateway);

    // Revision 1 holds the unattempted send and publishes a single held match record.
    let first = f.gateway.run_phone_rules(now, 0).unwrap();
    assert_eq!(first.sends_held, 1);
    assert_eq!(first.sends_refused, 0);
    assert!(first.progressed);
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    assert_eq!(
        matches_outcomes(&f),
        vec![("r1".to_owned(), vec!["held".to_owned()])]
    );

    // Revision 2 flips the same rule id to `refuseSend`. The held command is still unattempted, so
    // the settlement pass re-examines it, refuses it, retires it as `FailedBeforeSubmission`, and
    // publishes the refusal as a separate match record whose outcome-bearing id does not collide
    // with the prior held record's id.
    write_rules(&mut f, refuse_rule(), now + 1_000);
    let second = f.gateway.run_phone_rules(now + 1_000, 0).unwrap();
    assert_eq!(second.sends_held, 0);
    assert_eq!(second.sends_refused, 1);
    assert!(second.progressed);
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    assert_eq!(
        matches_outcomes(&f),
        vec![
            ("r1".to_owned(), vec!["refused".to_owned()]),
            ("r1".to_owned(), vec!["held".to_owned()]),
        ]
    );
    let message = only_message(&f.desktop, conversation);
    assert_eq!(message.send_state, Some(SendState::FailedBeforeSubmission));

    // A later idle pass re-publishes nothing: same-outcome replays dedupe, the refused command is
    // retired so it is gone from the candidate set, and the feed still lists exactly the two
    // outcomes in newest-first order.
    let idle = f.gateway.run_phone_rules(now + 2_000, 0).unwrap();
    assert_eq!(idle.sends_held, 0);
    assert_eq!(idle.sends_refused, 0);
    assert!(!idle.progressed);
    f.server.upload(&f.gateway);
    f.server.sync(&f.desktop);
    assert_eq!(
        matches_outcomes(&f),
        vec![
            ("r1".to_owned(), vec!["refused".to_owned()]),
            ("r1".to_owned(), vec!["held".to_owned()]),
        ]
    );
}
