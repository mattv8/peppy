//! Phone rules on the gateway's message and state path: the cursor over captured messages,
//! `archive`, `pin` and `markSeen` effects, match records and their daily cap, the gateway pass
//! bounds, locked keys, state publication, and the local switches, counts and notices.
mod common;

use common::*;
use peppy_client_core::ConversationFolder;
use peppy_client_core::one_time_code::detect;
use peppy_client_core::phone_rules::PHONE_RULES_REPUBLISH_FLOOR_MS;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;
use tempfile::TempDir;

const PLUGIN: &str = "dev.peppy.rules";
const OTHER_PLUGIN: &str = "dev.peppy.organise";
const NAME: &str = "Rules";
const HOUR_MS: i64 = 60 * 60_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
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

fn rule_set(rules: Value) -> peppy_phone_rules::RuleSet {
    serde_json::from_value(json!({"rules": rules})).unwrap()
}

fn message_rule(id: &str, condition: Value, actions: Value, record: bool) -> Value {
    let mut actions = actions.as_array().unwrap().clone();
    if record {
        actions.push(json!("recordMatch"));
    }
    json!({
        "id": id,
        "trigger": "messageReceived",
        "conditions": [condition],
        "actions": actions
    })
}

fn sender_rule(id: &str, actions: Value, record: bool) -> Value {
    message_rule(
        id,
        json!({"type": "address", "anyOf": [ADDRESS]}),
        actions,
        record,
    )
}

fn write(
    server: &mut Server,
    writer: &Client,
    gateway: DeviceId,
    plugin: &str,
    rules: Value,
    at_ms: i64,
) {
    writer
        .set_phone_rule_set(gateway, plugin, NAME, &rule_set(rules), at_ms)
        .unwrap();
    server.upload(writer);
}

struct Pair {
    _dir: TempDir,
    vault: Vault,
    gateway_cfg: ClientConfig,
    desktop_cfg: ClientConfig,
    gateway: Client,
    desktop: Client,
    server: Server,
}

fn pair() -> Pair {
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
    server.sync(&gateway);
    Pair {
        _dir: dir,
        vault,
        gateway_cfg,
        desktop_cfg,
        gateway,
        desktop,
        server,
    }
}

impl Pair {
    fn gateway_id(&self) -> DeviceId {
        self.gateway_cfg.device_id
    }

    fn rules(&mut self, plugin: &str, rules: Value, at_ms: i64) {
        let gateway = self.gateway_id();
        write(
            &mut self.server,
            &self.desktop,
            gateway,
            plugin,
            rules,
            at_ms,
        );
        self.server.sync(&self.gateway);
    }

    fn capture(&mut self, body: &str, provider: &str) -> Captured {
        self.capture_from(ADDRESS, body, provider)
    }

    /// Captures an SMS from `sender`; each sender address is its own conversation.
    fn capture_from(&mut self, sender: &str, body: &str, provider: &str) -> Captured {
        let captured = self
            .gateway
            .capture_incoming(IncomingSms {
                sender_address: sender.into(),
                ..incoming(body, provider)
            })
            .unwrap();
        self.server.upload(&self.gateway);
        self.server.sync(&self.desktop);
        captured
    }

    fn folder(&self, conversation: ConversationId) -> ConversationFolder {
        self.gateway.conversation_pin_state(conversation).unwrap().1
    }

    fn pinned(&self, conversation: ConversationId) -> bool {
        self.gateway.conversation_pin_state(conversation).unwrap().0
    }

    fn seen(&self, conversation: ConversationId) -> bool {
        only_message(&self.gateway, conversation).seen
    }
}

#[test]
fn first_run_sets_the_cursor_so_earlier_messages_never_fire() {
    let mut p = pair();
    let captured = p.capture("before the rule", "g-1");
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    let report = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(report.messages_matched, 0);
    assert_eq!(
        p.folder(captured.conversation_id),
        ConversationFolder::Inbox
    );
}

#[test]
fn idle_passes_do_not_write_with_or_without_settled_entries() {
    let mut p = pair();
    let now = now_ms();
    p.gateway.run_phone_rules(now, 0).unwrap();
    let observer = raw(&p.gateway_cfg.database_path);
    let version = || {
        observer
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    observer.execute_batch("BEGIN IMMEDIATE").unwrap();
    p.gateway.run_phone_rules(now, 0).unwrap();
    p.gateway.phone_rules_overview(now).unwrap();
    assert!(p.gateway.take_phone_rules_notices().unwrap().is_empty());
    assert_eq!(version(), before);
    observer.execute_batch("ROLLBACK").unwrap();

    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now,
    );
    p.gateway.run_phone_rules(now, 0).unwrap();
    p.gateway.phone_rules_overview(now).unwrap();
    let before = version();
    observer.execute_batch("BEGIN IMMEDIATE").unwrap();
    p.gateway.run_phone_rules(now, 0).unwrap();
    p.gateway.phone_rules_overview(now).unwrap();
    assert!(p.gateway.take_phone_rules_notices().unwrap().is_empty());
    assert_eq!(version(), before);
    observer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn withdrawing_last_rule_publishes_empty_state() {
    let mut p = pair();
    let now = now_ms();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive", json!(["archive"]), false)]),
        now,
    );
    assert_eq!(
        p.gateway.run_phone_rules(now, 0).unwrap().records_published,
        1
    );
    assert!(
        p.desktop
            .withdraw_phone_rule_set(p.gateway_id(), PLUGIN, now + 1)
            .unwrap()
    );
    p.server.upload(&p.desktop);
    p.server.sync(&p.gateway);
    assert_eq!(
        p.gateway
            .run_phone_rules(now + 1, 0)
            .unwrap()
            .records_published,
        1
    );
    let published: String = raw(&p.gateway_cfg.database_path)
        .query_row(
            "SELECT v FROM metadata WHERE k='phone_rules_state_published'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&published).unwrap()["entries"],
        json!([])
    );
}

#[test]
fn revision_sync_preserves_switches_and_week_counts_cover_seven_days() {
    let mut p = pair();
    let now = now_ms();
    p.gateway
        .set_phone_rule_entry_enabled(PLUGIN, p.desktop_cfg.device_id, false)
        .unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now,
    );
    let first = p.gateway.phone_rules_overview(now).unwrap();
    assert!(!first.entries[0].enabled);
    assert_eq!(first.entries[0].changed_at_ms, Some(now));
    let conn = raw(&p.gateway_cfg.database_path);
    let day = now.div_euclid(24 * HOUR_MS);
    for (offset, organized, held, refused) in [(0, 1, 2, 3), (6, 4, 5, 6), (7, 100, 100, 100)] {
        conn.execute("INSERT INTO phone_rule_counts(plugin_id,writer_device_id,utc_day,organized,held,refused) VALUES(?1,?2,?3,?4,?5,?6)",
            params![PLUGIN, p.desktop_cfg.device_id.to_string(), day - offset, organized, held, refused]).unwrap();
    }
    let view = p.gateway.phone_rules_overview(now).unwrap();
    assert_eq!(
        (
            view.entries[0].organized_7d,
            view.entries[0].held_7d,
            view.entries[0].refused_7d
        ),
        (5, 7, 9)
    );
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-new", json!(["archive"]), false)]),
        now + 1,
    );
    let view = p.gateway.phone_rules_overview(now + 1).unwrap();
    assert!(!view.entries[0].enabled);
    assert_eq!(view.entries[0].changed_at_ms, Some(now + 1));
}

#[test]
fn an_incoming_sms_after_an_archive_rule_is_archived_once() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    let captured = p.capture("archive me", "g-2");
    let first = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(first.messages_matched, 1);
    assert!(first.progressed);
    assert_eq!(
        p.folder(captured.conversation_id),
        ConversationFolder::Archived
    );
    let second = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert!(!second.progressed);
    assert_eq!(second.messages_matched, 0);
}

#[test]
fn pin_and_mark_seen_each_apply_once_and_together() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule(
            "tidy",
            json!(["pin", "markSeen", "archive"]),
            false
        )]),
        now_ms(),
    );
    let captured = p.capture("tidy me", "g-3");
    assert!(!p.seen(captured.conversation_id));
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert!(p.pinned(captured.conversation_id));
    assert!(p.seen(captured.conversation_id));
    assert_eq!(
        p.folder(captured.conversation_id),
        ConversationFolder::Archived
    );
    assert!(!p.gateway.run_phone_rules(now_ms(), 0).unwrap().progressed);
}

#[test]
fn a_one_time_code_body_never_triggers_a_rule() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    let body = "469538 is your verification code for your account.";
    assert!(detect(body).is_some());
    let captured = p.capture(body, "g-4");
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(
        p.folder(captured.conversation_id),
        ConversationFolder::Inbox
    );
}

#[test]
fn imported_outgoing_other_device_and_stale_messages_are_skipped_and_the_cursor_moves_on() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );

    let imported = p
        .gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: ADDRESS.into(),
            body: "imported".into(),
            provider_message_id: Some("g-5".into()),
            imported: true,
        })
        .unwrap();
    p.desktop
        .queue_send(
            sms(ConversationId::new(), "outgoing"),
            route(&p.gateway_cfg),
        )
        .unwrap();
    let desktop_capture = p
        .desktop
        .capture_incoming(incoming("from desktop", "d-1"))
        .unwrap();
    p.server.upload(&p.desktop);
    p.server.sync(&p.gateway);
    let stale = p.capture("too old", "g-6");
    raw(&p.gateway_cfg.database_path)
        .execute(
            "UPDATE messages SET sort_at_ms=sort_at_ms-? WHERE effective_conversation_id=?",
            params![25 * HOUR_MS, stale.conversation_id.to_string()],
        )
        .unwrap();

    let report = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(report.messages_matched, 0);
    assert_eq!(
        p.folder(imported.conversation_id),
        ConversationFolder::Inbox
    );
    assert_eq!(p.folder(stale.conversation_id), ConversationFolder::Inbox);
    assert_eq!(
        p.folder(desktop_capture.conversation_id),
        ConversationFolder::Inbox
    );

    let fresh = p.capture("fresh after the skips", "g-7");
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(
        p.folder(fresh.conversation_id),
        ConversationFolder::Archived
    );
}

#[test]
fn a_conversation_in_spam_or_archived_is_not_moved_by_archive() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([message_rule(
            "ping",
            json!({"type": "bodyContains", "anyOf": ["ping"]}),
            json!(["archive"]),
            true
        )]),
        now_ms(),
    );
    let spam = p.capture_from("+15555550199", "ping spam", "g-8");
    p.gateway
        .set_conversation_folder(spam.conversation_id, ConversationFolder::Spam)
        .unwrap();
    let archived = p.capture("ping archived", "g-9");
    p.gateway
        .set_conversation_folder(archived.conversation_id, ConversationFolder::Archived)
        .unwrap();
    let report = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(p.folder(spam.conversation_id), ConversationFolder::Spam);
    assert_eq!(
        p.folder(archived.conversation_id),
        ConversationFolder::Archived
    );
    assert_eq!(report.messages_matched, 2);
    p.server.upload(&p.gateway);
    p.server.sync(&p.desktop);
    assert_eq!(
        p.desktop
            .phone_rule_matches(p.gateway_id(), PLUGIN, None, 10)
            .unwrap()
            .iter()
            .filter(|record| record.outcomes == vec!["recorded".to_string()])
            .count(),
        2
    );
}

#[test]
fn record_match_publishes_once_per_message_and_a_replayed_cursor_does_not_duplicate() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), true)]),
        now_ms(),
    );
    p.capture("recorded", "g-10");
    let report = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(
        report.records_published, 2,
        "one match and one state record"
    );

    let cursor = raw(&p.gateway_cfg.database_path)
        .query_row(
            "SELECT v FROM metadata WHERE k='phone_rules_message_cursor'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
    raw(&p.gateway_cfg.database_path)
        .execute(
            "UPDATE metadata SET v=? WHERE k='phone_rules_message_cursor'",
            params![(cursor.parse::<i64>().unwrap() - 1).to_string()],
        )
        .unwrap();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();

    p.server.upload(&p.gateway);
    p.server.sync(&p.desktop);
    let matches = p
        .desktop
        .phone_rule_matches(p.gateway_id(), PLUGIN, None, 100)
        .unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].rule_id, "archive-known");
}

#[test]
fn a_rule_without_record_match_publishes_nothing() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    p.capture("silent", "g-11");
    assert_eq!(
        p.gateway
            .run_phone_rules(now_ms(), 0)
            .unwrap()
            .records_published,
        1
    );
    p.server.upload(&p.gateway);
    p.server.sync(&p.desktop);
    assert!(
        p.desktop
            .phone_rule_matches(p.gateway_id(), PLUGIN, None, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn body_contains_is_checked_against_the_real_body_case_insensitively() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([message_rule(
            "parcel",
            json!({"type": "bodyContains", "anyOf": ["PARCEL"]}),
            json!(["pin"]),
            false
        )]),
        now_ms(),
    );
    let yes = p.capture_from("+15555550199", "Your Parcel arrived", "g-12");
    let no = p.capture("Your order shipped", "g-13");
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert!(p.pinned(yes.conversation_id));
    assert!(!p.pinned(no.conversation_id));
}

#[test]
fn more_than_one_batch_of_candidates_takes_two_calls() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    for index in 0..21 {
        p.capture(&format!("batch {index}"), &format!("b-{index}"));
    }
    let first = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert!(first.more);
    let second = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert!(!second.more);
}

#[test]
fn locked_keys_return_the_default_report_and_move_nothing() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    let captured = p.capture("locked", "g-14");
    let path = p.gateway_cfg.database_path.clone();
    drop(p.gateway);

    let locked = open(&p.gateway_cfg);
    let report = locked.run_phone_rules(now_ms(), 60).unwrap();
    assert_eq!(report.messages_scanned, 0);
    assert!(!report.progressed);
    assert_eq!(report.records_published, 0);
    let stored: String = raw(&path)
        .query_row(
            "SELECT v FROM metadata WHERE k='phone_rules_utc_offset'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, "0");
    drop(locked);

    let gateway = unlocked(&p.gateway_cfg, &p.vault);
    assert_eq!(
        gateway
            .conversation_pin_state(captured.conversation_id)
            .unwrap()
            .1,
        ConversationFolder::Inbox
    );
    assert!(gateway.run_phone_rules(now_ms(), 0).unwrap().progressed);
}

#[test]
fn state_is_published_on_change_and_on_the_floor_only() {
    let mut p = pair();
    let start = now_ms();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        start,
    );
    assert_eq!(
        p.gateway
            .run_phone_rules(start, 0)
            .unwrap()
            .records_published,
        1
    );
    assert_eq!(
        p.gateway
            .run_phone_rules(start, 0)
            .unwrap()
            .records_published,
        0
    );
    p.gateway
        .set_phone_rule_entry_enabled(PLUGIN, p.desktop_cfg.device_id, false)
        .unwrap();
    assert_eq!(
        p.gateway
            .run_phone_rules(start, 0)
            .unwrap()
            .records_published,
        1
    );
    p.server.upload(&p.gateway);
    p.server.sync(&p.desktop);
    assert_eq!(
        p.desktop
            .phone_rule_set(p.gateway_id(), PLUGIN)
            .unwrap()
            .unwrap()
            .status
            .as_deref(),
        Some("switched_off")
    );
    p.gateway
        .set_phone_rule_entry_enabled(PLUGIN, p.desktop_cfg.device_id, true)
        .unwrap();
    assert_eq!(
        p.gateway
            .run_phone_rules(start + 1, 0)
            .unwrap()
            .records_published,
        1
    );
    assert_eq!(
        p.gateway
            .run_phone_rules(start + 1 + PHONE_RULES_REPUBLISH_FLOOR_MS, 0)
            .unwrap()
            .records_published,
        1
    );
    p.server.upload(&p.gateway);
    p.server.sync(&p.desktop);
    assert_eq!(
        p.desktop
            .phone_rule_set(p.gateway_id(), PLUGIN)
            .unwrap()
            .unwrap()
            .status
            .as_deref(),
        Some("active")
    );
}

#[test]
fn overview_reports_status_counts_changes_and_the_send_power_page() {
    let mut p = pair();
    let t1 = now_ms();
    p.gateway.run_phone_rules(t1, 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        t1,
    );
    p.capture("counted", "g-15");
    p.gateway.run_phone_rules(t1, 0).unwrap();
    let overview = p.gateway.phone_rules_overview(t1).unwrap();
    assert!(overview.master_enabled);
    let entry = &overview.entries[0];
    assert_eq!(entry.status, "active");
    assert_eq!(entry.organized_7d, 1);
    assert_eq!(entry.changed_at_ms, Some(t1));
    assert!(!entry.unopened_send_power);
    assert_eq!(entry.plugin_name, NAME);

    let t2 = t1 + HOUR_MS;
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-new", json!(["archive"]), false)]),
        t2,
    );
    p.server.sync(&p.gateway);
    assert_eq!(
        p.gateway.phone_rules_overview(t2).unwrap().entries[0].changed_at_ms,
        Some(t2)
    );

    p.rules(
        OTHER_PLUGIN,
        json!([{"id": "refuse-known", "trigger": "sendDispatch", "conditions": [{"type": "address", "anyOf": [ADDRESS]}], "actions": ["refuseSend"]}]),
        t2,
    );
    p.server.sync(&p.gateway);
    let overview = p.gateway.phone_rules_overview(t2).unwrap();
    let send_entry = overview
        .entries
        .iter()
        .find(|entry| entry.plugin_id == OTHER_PLUGIN)
        .unwrap();
    assert!(send_entry.unopened_send_power);
    p.gateway
        .mark_phone_rule_entry_opened(OTHER_PLUGIN, p.desktop_cfg.device_id)
        .unwrap();
    let overview = p.gateway.phone_rules_overview(t2).unwrap();
    assert!(
        !overview
            .entries
            .iter()
            .find(|entry| entry.plugin_id == OTHER_PLUGIN)
            .unwrap()
            .unopened_send_power
    );
}

#[test]
fn notices_come_once_for_a_gating_entry_and_never_for_an_organising_one() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    assert!(p.gateway.take_phone_rules_notices().unwrap().is_empty());

    let refuse = |id: &str| json!([{"id": id, "trigger": "sendDispatch", "conditions": [{"type": "address", "anyOf": [ADDRESS]}], "actions": ["refuseSend"]}]);
    p.rules(PLUGIN, refuse("refuse-known"), now_ms());
    let notices = p.gateway.take_phone_rules_notices().unwrap();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].can_refuse);
    assert!(!notices[0].can_hold);
    assert!(p.gateway.take_phone_rules_notices().unwrap().is_empty());

    p.rules(PLUGIN, refuse("refuse-again"), now_ms() + 5);
    assert!(p.gateway.take_phone_rules_notices().unwrap().is_empty());
}

#[test]
fn capability_publication_waits_while_decoder_recovery_is_pending() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway", &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let path = gateway_cfg.database_path.clone();
    let revision: String = raw(&path)
        .query_row(
            "SELECT v FROM metadata WHERE k='decoder_revision:1'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    raw(&path)
        .execute("UPDATE metadata SET v='0' WHERE k='decoder_revision:1'", [])
        .unwrap();
    assert!(!gateway.publish_phone_rules_capability(now_ms()).unwrap());
    raw(&path)
        .execute(
            "UPDATE metadata SET v=? WHERE k='decoder_revision:1'",
            params![revision],
        )
        .unwrap();

    assert!(gateway.publish_phone_rules_capability(now_ms()).unwrap());
}

#[test]
fn a_pass_spends_its_batch_on_candidates_not_on_matches() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    for index in 0..230 {
        let body = format!("plain {index}");
        p.gateway
            .capture_incoming(IncomingSms {
                sender_address: format!("+1666{index:07}"),
                ..incoming(&body, &format!("plain-{index}"))
            })
            .unwrap();
    }
    p.capture("the match", "the-match");

    let first = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    assert_eq!(first.messages_scanned, 20);
    assert_eq!(first.messages_matched, 0);
    assert!(first.more);

    let mut matched = first.messages_matched;
    let mut calls = 1;
    let mut report = first;
    while report.more {
        report = p.gateway.run_phone_rules(now_ms(), 0).unwrap();
        matched += report.messages_matched;
        calls += 1;
        assert!(calls < 20, "the pass must finish");
    }
    assert_eq!(matched, 1);
    assert!(report.messages_scanned <= 20);
}

#[test]
fn two_rules_that_request_the_same_archive_both_report_it() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-a", json!(["archive"]), true)]),
        now_ms(),
    );
    p.rules(
        OTHER_PLUGIN,
        json!([sender_rule("archive-b", json!(["archive"]), true)]),
        now_ms(),
    );
    p.capture("both want it", "both-archive");
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.server.upload(&p.gateway);
    p.server.sync(&p.desktop);

    for plugin in [PLUGIN, OTHER_PLUGIN] {
        let matches = p
            .desktop
            .phone_rule_matches(p.gateway_id(), plugin, None, 100)
            .unwrap();
        assert_eq!(matches.len(), 1, "{plugin}");
        assert_eq!(matches[0].outcomes, vec!["archived".to_owned()], "{plugin}");
    }
}

#[test]
fn an_extreme_clock_does_not_panic_the_message_pass() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    p.capture("extreme clock", "extreme-clock");
    assert!(matches!(
        p.gateway.run_phone_rules(i64::MIN, 0),
        Err(peppy_client_core::Error::InvalidRequest(_))
    ));
    let report = p
        .gateway
        .run_phone_rules(i64::MAX, 0)
        .expect("extreme clock is valid");
    assert_eq!(report.messages_scanned, 1);
    assert_eq!(report.messages_matched, 0);
}

#[test]
fn counts_older_than_seven_days_leave_the_weekly_totals() {
    let mut p = pair();
    p.gateway.run_phone_rules(now_ms(), 0).unwrap();
    p.rules(
        PLUGIN,
        json!([sender_rule("archive-known", json!(["archive"]), false)]),
        now_ms(),
    );
    let now = now_ms();
    let today = now.div_euclid(24 * 60 * 60_000);
    let writer = p.desktop_cfg.device_id.to_string();
    let counts = raw(&p.gateway_cfg.database_path);
    for (day, organised) in [(today - 7, 9), (today - 6, 2), (today, 1)] {
        counts
            .execute(
                "INSERT INTO phone_rule_counts(plugin_id,writer_device_id,utc_day,organized) VALUES(?,?,?,?)",
                params![PLUGIN, writer, day, organised],
            )
            .unwrap();
    }

    let overview = p.gateway.phone_rules_overview(now).unwrap();
    let entry = overview
        .entries
        .iter()
        .find(|entry| entry.plugin_id == PLUGIN)
        .unwrap();
    assert_eq!(entry.organized_7d, 3);
}
