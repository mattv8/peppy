//! The gateway's local side of phone rules: the switches, the read-only overview, the one-time
//! notices, the state record it publishes, and the pass that runs everything once per call.

use super::bookkeeping::{advance_cursor, stored_cursor, utc_day};
use super::evaluate::{MASTER_KEY, SendRules, UTC_OFFSET_KEY, active_entries, master_enabled};
use super::messages;
use super::payload::{PhoneRuleStateEntry, PhoneRuleStateRecord, plugin_id_ok};
use super::produce::{PHONE_RULES_REPUBLISH_FLOOR_MS, enqueue_state};
use super::settle::{Settlement, settle};
use crate::{
    Client, Ctx, DeviceId, Error, Store, ensure_recovery_complete, get_meta, restore_guarded,
    set_meta, to_i64,
};
use peppy_phone_rules::{Action, Rule, RuleSet};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

/// A state record lists at most this many entries, in evaluation order. Later entries are not
/// published; their status is still shown on the phone's page.
const MAX_STATE_ENTRIES: usize = 64;
const STATE_PUBLISHED_KEY: &str = "phone_rules_state_published";
const REPUBLISH_FLOOR_MS: i64 = PHONE_RULES_REPUBLISH_FLOOR_MS;
const WEEK_DAYS: i64 = 7;

/// What one gateway pass did. Counts are for this call only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneRulesPassReport {
    pub messages_scanned: u32,
    pub messages_matched: u32,
    pub sends_held: u32,
    pub sends_refused: u32,
    pub records_published: u32,
    /// True when a batch limit was hit and another call would do more.
    pub more: bool,
    /// True when anything durable changed (an effect, a retirement, a published record).
    pub progressed: bool,
}

/// One entry as the gateway knows it: the row, its local switch and its status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneRuleEntryView {
    pub plugin_id: String,
    pub plugin_name: String,
    pub writer_device_id: DeviceId,
    pub logical_revision: u64,
    /// The entry's local switch.
    pub enabled: bool,
    /// `active`, `switched_off`, `invalid` or `over_limit`.
    pub status: String,
    /// The entry's rules; empty when the entry is invalid.
    pub rules: Vec<Rule>,
    pub organized_7d: u64,
    pub held_7d: u64,
    pub refused_7d: u64,
    pub changed_at_ms: Option<i64>,
    /// Gates sends and its page has never been opened on this phone.
    pub unopened_send_power: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneRulesOverview {
    pub master_enabled: bool,
    pub entries: Vec<PhoneRuleEntryView>,
}

/// An entry that gained the power to hold or refuse sends, for the one-time notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneRulesNotice {
    pub plugin_id: String,
    pub writer_device_id: DeviceId,
    pub can_hold: bool,
    pub can_refuse: bool,
}

/// A stored row of this gateway's rule sets, with its local bookkeeping.
pub(crate) struct EntryRow {
    pub(crate) plugin_id: String,
    pub(crate) plugin_name: String,
    pub(crate) writer: DeviceId,
    pub(crate) revision: u64,
    pub(crate) valid: bool,
    pub(crate) enabled: bool,
    pub(crate) rule_set_json: String,
    pub(crate) send_power_opened: bool,
    pub(crate) changed_at_ms: Option<i64>,
    seen_revision: Option<i64>,
}

impl EntryRow {
    fn needs_revision_sync(&self) -> Result<bool, Error> {
        Ok(self.seen_revision != Some(to_i64(self.revision)?))
    }
}

/// What was last published, so an unchanged state is not published again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PublishedState {
    master_enabled: bool,
    entries: Vec<PhoneRuleStateEntry>,
    at_ms: i64,
}

#[derive(Clone, Copy)]
enum LocalFlag {
    Enabled,
    SendPowerOpened,
    SendPowerNotified,
}

impl LocalFlag {
    fn column(self) -> &'static str {
        match self {
            LocalFlag::Enabled => "enabled",
            LocalFlag::SendPowerOpened => "send_power_opened",
            LocalFlag::SendPowerNotified => "send_power_notified",
        }
    }
}

fn set_local_flag(
    conn: &Connection,
    plugin: &str,
    writer: DeviceId,
    flag: LocalFlag,
    value: bool,
) -> Result<(), Error> {
    let column = flag.column();
    conn.execute(
        &format!(
            "INSERT INTO phone_rule_local(plugin_id,writer_device_id,{column}) VALUES(?1,?2,?3) \
             ON CONFLICT(plugin_id,writer_device_id) DO UPDATE SET {column}=excluded.{column}"
        ),
        params![plugin, writer.to_string(), value],
    )?;
    Ok(())
}

/// Every stored, non-withdrawn row of this gateway, in evaluation order.
pub(crate) fn entry_rows(conn: &Connection, gateway: DeviceId) -> Result<Vec<EntryRow>, Error> {
    let mut statement = conn.prepare(
        "SELECT s.plugin_id,s.plugin_name,s.writer_device_id,s.logical_revision,s.valid,COALESCE(l.enabled,1),\
         s.rule_set_json,COALESCE(l.send_power_opened,0),l.changed_at_ms,l.seen_revision \
         FROM phone_rule_sets s LEFT JOIN phone_rule_local l \
         ON l.plugin_id=s.plugin_id AND l.writer_device_id=s.writer_device_id \
         WHERE s.gateway_device_id=?1 AND s.withdrawn=0 ORDER BY s.plugin_id,s.writer_device_id",
    )?;
    let rows = statement
        .query_map([gateway.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, bool>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<i64>>(9)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|row| {
            Ok(EntryRow {
                plugin_id: row.0,
                plugin_name: row.1,
                writer: super::evaluate::parse_device(&row.2)?,
                revision: u64::try_from(row.3).map_err(|_| Error::Database)?,
                valid: row.4,
                enabled: row.5,
                rule_set_json: row.6,
                send_power_opened: row.7,
                changed_at_ms: row.8,
                seen_revision: row.9,
            })
        })
        .collect()
}

/// The status of each row, computed the way evaluation selects active entries: invalid first,
/// then switched off, then the first `MAX_ACTIVE_ENTRIES` of the rest are active.
pub(crate) fn statuses(master: bool, rows: &[EntryRow]) -> Vec<&'static str> {
    let mut active = 0;
    rows.iter()
        .map(|row| {
            if !row.valid {
                "invalid"
            } else if !master || !row.enabled {
                "switched_off"
            } else if active < super::evaluate::MAX_ACTIVE_ENTRIES {
                active += 1;
                "active"
            } else {
                "over_limit"
            }
        })
        .collect()
}

/// Records, for each row, the revision the gateway last saw and when it changed. Creates the local
/// row when it is missing.
fn sync_revisions_rows(conn: &Connection, rows: &[EntryRow], now_ms: i64) -> Result<(), Error> {
    for row in rows {
        if !row.needs_revision_sync()? {
            continue;
        }
        conn.execute(
            "INSERT INTO phone_rule_local(plugin_id,writer_device_id,seen_revision,changed_at_ms) VALUES(?1,?2,?3,?4) \
             ON CONFLICT(plugin_id,writer_device_id) DO UPDATE SET seen_revision=excluded.seen_revision,\
             changed_at_ms=excluded.changed_at_ms WHERE phone_rule_local.seen_revision<>excluded.seen_revision",
            params![row.plugin_id, row.writer.to_string(), to_i64(row.revision)?, now_ms],
        )?;
    }
    Ok(())
}

fn parse_rules(json: &str) -> Vec<Rule> {
    serde_json::from_str::<RuleSet>(json)
        .map(|set| set.rules)
        .unwrap_or_default()
}

fn week_totals(conn: &Connection, row: &EntryRow, today: i64) -> Result<(u64, u64, u64), Error> {
    let totals: (i64, i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(organized),0),COALESCE(SUM(held),0),COALESCE(SUM(refused),0) FROM phone_rule_counts \
         WHERE plugin_id=?1 AND writer_device_id=?2 AND utc_day BETWEEN ?3 AND ?4",
        params![
            row.plugin_id,
            row.writer.to_string(),
            today - (WEEK_DAYS - 1),
            today
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok((
        u64::try_from(totals.0).map_err(|_| Error::Database)?,
        u64::try_from(totals.1).map_err(|_| Error::Database)?,
        u64::try_from(totals.2).map_err(|_| Error::Database)?,
    ))
}

fn entry_view(
    conn: &Connection,
    row: EntryRow,
    status: &str,
    now_ms: i64,
) -> Result<PhoneRuleEntryView, Error> {
    let today = utc_day(now_ms);
    let rules = if row.valid {
        parse_rules(&row.rule_set_json)
    } else {
        Vec::new()
    };
    let gates = rules.iter().any(|rule| {
        rule.actions.contains(&Action::HoldSend) || rule.actions.contains(&Action::RefuseSend)
    });
    let (organized_7d, held_7d, refused_7d) = week_totals(conn, &row, today)?;
    Ok(PhoneRuleEntryView {
        organized_7d,
        held_7d,
        refused_7d,
        plugin_id: row.plugin_id,
        plugin_name: row.plugin_name,
        writer_device_id: row.writer,
        logical_revision: row.revision,
        enabled: row.enabled,
        status: status.to_owned(),
        rules,
        changed_at_ms: row.changed_at_ms,
        unopened_send_power: gates && !row.send_power_opened,
    })
}

fn state_entries(rows: &[EntryRow], statuses: &[&'static str]) -> Vec<PhoneRuleStateEntry> {
    rows.iter()
        .zip(statuses)
        .take(MAX_STATE_ENTRIES)
        .map(|(row, status)| PhoneRuleStateEntry {
            plugin_id: row.plugin_id.clone(),
            writer_device_id: row.writer,
            logical_revision: row.revision,
            status: (*status).to_owned(),
        })
        .collect()
}

fn build_overview(
    conn: &Connection,
    rows: Vec<EntryRow>,
    now_ms: i64,
) -> Result<PhoneRulesOverview, Error> {
    let master = master_enabled(conn)?;
    let statuses = statuses(master, &rows);
    let mut entries = Vec::with_capacity(rows.len());
    for (row, status) in rows.into_iter().zip(statuses) {
        entries.push(entry_view(conn, row, status, now_ms)?);
    }
    Ok(PhoneRulesOverview {
        master_enabled: master,
        entries,
    })
}

/// Computes the next state when changed or due for republishing, without writing it.
/// The caller publishes the returned state in a transaction.
fn state_publication_if_due(
    conn: &Connection,
    master: bool,
    entries: Vec<PhoneRuleStateEntry>,
    now_ms: i64,
) -> Result<Option<PublishedState>, Error> {
    let last: Option<PublishedState> =
        get_meta(conn, STATE_PUBLISHED_KEY)?.and_then(|json| serde_json::from_str(&json).ok());
    let changed = match &last {
        Some(previous) => previous.master_enabled != master || previous.entries != entries,
        None => !entries.is_empty(),
    };
    let due = !entries.is_empty()
        && last
            .as_ref()
            .is_some_and(|previous| now_ms.saturating_sub(previous.at_ms) >= REPUBLISH_FLOOR_MS);
    if !changed && !due {
        return Ok(None);
    }
    Ok(Some(PublishedState {
        master_enabled: master,
        entries,
        at_ms: now_ms,
    }))
}

fn publish_state(tx: &Transaction<'_>, ctx: &Ctx, published: &PublishedState) -> Result<(), Error> {
    enqueue_state(
        tx,
        ctx,
        &PhoneRuleStateRecord {
            gateway_device_id: ctx.device_id,
            master_enabled: published.master_enabled,
            entries: published.entries.clone(),
            observed_at_ms: published.at_ms,
        },
    )?;
    set_meta(
        tx,
        STATE_PUBLISHED_KEY,
        &serde_json::to_string(&published).map_err(|_| Error::Database)?,
    )?;
    Ok(())
}

/// Removes the rule sets written by revoked producers. This gateway's local switch and counts for an
/// entry go with its last rule set here; rule sets addressed to other gateways do not keep them.
pub(crate) fn forget_writers(
    conn: &Connection,
    gateway: DeviceId,
    writers: &[String],
) -> Result<(), Error> {
    for writer in writers {
        let plugins: Vec<String> = {
            let mut statement = conn.prepare(
                "SELECT plugin_id FROM phone_rule_sets WHERE gateway_device_id=?1 AND writer_device_id=?2",
            )?;
            statement
                .query_map(params![gateway.to_string(), writer], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        conn.execute(
            "DELETE FROM phone_rule_sets WHERE gateway_device_id=?1 AND writer_device_id=?2",
            params![gateway.to_string(), writer],
        )?;
        for plugin in plugins {
            conn.execute(
                "DELETE FROM phone_rule_local WHERE plugin_id=?1 AND writer_device_id=?2",
                params![plugin, writer],
            )?;
            conn.execute(
                "DELETE FROM phone_rule_counts WHERE plugin_id=?1 AND writer_device_id=?2",
                params![plugin, writer],
            )?;
        }
    }
    Ok(())
}

fn keys_ready(store: &Store) -> bool {
    store
        .active_epoch
        .is_some_and(|epoch| store.keys.contains_key(&epoch))
}

impl Client {
    /// The gateway pass step for phone rules. Stores the UTC offset when it changed, settles sends,
    /// publishes state when due, and runs message rules. Returns a default report without doing
    /// anything when keys for the active epoch are unavailable or recovery is incomplete. A wall
    /// clock that is not positive is refused, since no stored record can carry it.
    pub fn run_phone_rules(
        &self,
        now_ms: i64,
        utc_offset_minutes: i32,
    ) -> Result<PhoneRulesPassReport, Error> {
        if now_ms <= 0 {
            return Err(Error::InvalidRequest("phone rule clock"));
        }
        let mut report = PhoneRulesPassReport::default();
        if !self.phone_rules_ready()? {
            return Ok(report);
        }
        self.store_utc_offset(utc_offset_minutes)?;
        self.settle_and_publish(now_ms, &mut report)?;
        self.pass_messages(now_ms, &mut report)?;
        Ok(report)
    }

    fn phone_rules_ready(&self) -> Result<bool, Error> {
        let guard = self.lock()?;
        match ensure_recovery_complete(&guard) {
            Ok(()) => Ok(keys_ready(&guard)),
            Err(Error::RecoveryPending) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn store_utc_offset(&self, minutes: i32) -> Result<(), Error> {
        let guard = self.lock()?;
        let value = minutes.to_string();
        if get_meta(&guard.conn, UTC_OFFSET_KEY)?.as_deref() != Some(value.as_str()) {
            set_meta(&guard.conn, UTC_OFFSET_KEY, &value)?;
        }
        Ok(())
    }

    fn settle_and_publish(
        &self,
        now_ms: i64,
        report: &mut PhoneRulesPassReport,
    ) -> Result<(), Error> {
        let mut guard = self.lock()?;
        let (conn, ctx) = guard.parts();
        let rows = entry_rows(conn, ctx.device_id)?;
        let master = master_enabled(conn)?;
        let needs_sync = rows.iter().try_fold(false, |needs, row| {
            Ok::<_, Error>(row.needs_revision_sync()? || needs)
        })?;
        let row_statuses = statuses(master, &rows);
        let entries = state_entries(&rows, &row_statuses);
        let state_to_publish = state_publication_if_due(conn, master, entries, now_ms)?;
        let send_rules = if row_statuses.contains(&"active")
            && ctx.active_epoch.is_some()
            && !restore_guarded(conn)?
        {
            let rules = SendRules::load(conn, ctx.device_id, now_ms)?;
            (!rules.is_empty()).then_some(rules)
        } else {
            None
        };
        if !needs_sync && send_rules.is_none() && state_to_publish.is_none() {
            return Ok(());
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if needs_sync {
            sync_revisions_rows(&tx, &rows, now_ms)?;
        }
        let settled: Settlement = if let Some(rules) = &send_rules {
            settle(&tx, &ctx, now_ms, rules)?
        } else {
            Settlement::default()
        };
        let published = state_to_publish.is_some();
        if let Some(state) = &state_to_publish {
            publish_state(&tx, &ctx, state)?;
        }
        tx.commit()?;
        report.sends_refused += settled.refused;
        report.sends_held += settled.held;
        report.records_published += settled.published + u32::from(published);
        report.more |= settled.more;
        report.progressed |= settled.retired || settled.published > 0 || published;
        Ok(())
    }

    fn pass_messages(&self, now_ms: i64, report: &mut PhoneRulesPassReport) -> Result<(), Error> {
        self.pass_messages_with(now_ms, report, |_| ())
    }

    /// The message pass. `between` runs after planning has released the lock and before any effect:
    /// the window in which a switch or a rule set may change. Tests use it to change state there.
    /// Each candidate advances the cursor in its own transaction; the scanned tail is then passed
    /// forward. A candidate that fails stops the pass with nothing after it consumed.
    fn pass_messages_with(
        &self,
        now_ms: i64,
        report: &mut PhoneRulesPassReport,
        between: impl FnOnce(&Client),
    ) -> Result<(), Error> {
        let plan = {
            let mut guard = self.lock()?;
            let (conn, ctx) = guard.parts();
            messages::plan(conn, ctx.device_id, now_ms)?
        };
        between(self);
        let mut stopped = false;
        for planned in &plan.planned {
            match self.apply_candidate(planned, now_ms, report) {
                Ok(()) => {}
                Err(Error::KeysUnavailable) => {
                    stopped = true;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        report.messages_scanned += plan.scanned;
        report.more |= plan.more && !stopped;
        if !stopped {
            let mut guard = self.lock()?;
            let (conn, _) = guard.parts();
            if stored_cursor(conn, messages::CURSOR_KEY)?
                .is_none_or(|stored| plan.scan_end > stored)
            {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                advance_cursor(&tx, messages::CURSOR_KEY, plan.scan_end)?;
                tx.commit()?;
            }
        }
        Ok(())
    }

    /// Read-only except for the lazy bookkeeping of `phone_rule_local`.
    pub fn phone_rules_overview(&self, now_ms: i64) -> Result<PhoneRulesOverview, Error> {
        let mut guard = self.lock()?;
        let gateway = guard.config.device_id;
        let rows = entry_rows(&guard.conn, gateway)?;
        let needs_sync = rows.iter().try_fold(false, |needs, row| {
            Ok::<_, Error>(row.needs_revision_sync()? || needs)
        })?;
        if needs_sync {
            let tx = guard
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            sync_revisions_rows(&tx, &rows, now_ms)?;
            let overview = build_overview(&tx, entry_rows(&tx, gateway)?, now_ms)?;
            tx.commit()?;
            return Ok(overview);
        }
        build_overview(&guard.conn, rows, now_ms)
    }
    /// The master switch. Local only: works while keys are locked, and no record turns it on.
    pub fn set_phone_rules_master_enabled(&self, enabled: bool) -> Result<(), Error> {
        let guard = self.lock()?;
        set_meta(&guard.conn, MASTER_KEY, if enabled { "1" } else { "0" })
    }

    /// One entry's local switch. Local only; no record changes it.
    pub fn set_phone_rule_entry_enabled(
        &self,
        plugin_id: &str,
        writer_device_id: DeviceId,
        enabled: bool,
    ) -> Result<(), Error> {
        if !plugin_id_ok(plugin_id) {
            return Err(Error::InvalidRequest("phone rule plugin id"));
        }
        let guard = self.lock()?;
        set_local_flag(
            &guard.conn,
            plugin_id,
            writer_device_id,
            LocalFlag::Enabled,
            enabled,
        )
    }

    /// Records that the phone's page for a send-gating entry was opened.
    pub fn mark_phone_rule_entry_opened(
        &self,
        plugin_id: &str,
        writer_device_id: DeviceId,
    ) -> Result<(), Error> {
        if !plugin_id_ok(plugin_id) {
            return Err(Error::InvalidRequest("phone rule plugin id"));
        }
        let guard = self.lock()?;
        set_local_flag(
            &guard.conn,
            plugin_id,
            writer_device_id,
            LocalFlag::SendPowerOpened,
            true,
        )
    }

    /// Active entries that gate sends and were never notified. Marks each as notified, so the
    /// notice is shown once per entry, never again for later revisions.
    pub fn take_phone_rules_notices(&self) -> Result<Vec<PhoneRulesNotice>, Error> {
        let mut guard = self.lock()?;
        let (conn, ctx) = guard.parts();
        let mut notices = Vec::new();
        for entry in active_entries(conn, ctx.device_id)? {
            if entry.notified || !entry.rules.gates_sends() {
                continue;
            }
            let actions = |action: Action| {
                entry
                    .rules
                    .rules
                    .iter()
                    .any(|rule| rule.actions.contains(&action))
            };
            notices.push(PhoneRulesNotice {
                can_hold: actions(Action::HoldSend),
                can_refuse: actions(Action::RefuseSend),
                plugin_id: entry.plugin_id.clone(),
                writer_device_id: entry.writer,
            });
        }
        if notices.is_empty() {
            return Ok(notices);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for notice in &notices {
            set_local_flag(
                &tx,
                &notice.plugin_id,
                notice.writer_device_id,
                LocalFlag::SendPowerNotified,
                true,
            )?;
        }
        tx.commit()?;
        Ok(notices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ClientConfig, ConversationFolder, ConversationId, DatabaseKey, IncomingSms, VaultId,
    };
    use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};
    use serde_json::{Value, json};
    use std::time::{SystemTime, UNIX_EPOCH};

    const PLUGIN: &str = "dev.peppy.rules";
    const ADDRESS: &str = "+15555550100";
    const PASSPHRASE: &str = "correct horse battery staple";

    struct Phone {
        _dir: tempfile::TempDir,
        client: Client,
        device: DeviceId,
    }

    fn now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    fn phone() -> Phone {
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key(PASSPHRASE, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let device = DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("phone.db"),
                vault_id,
                device_id: device,
            },
            DatabaseKey::new(&[11; 32]).unwrap(),
        )
        .unwrap();
        client.unlock(&profile, &header, PASSPHRASE).unwrap();
        Phone {
            _dir: dir,
            client,
            device,
        }
    }

    fn sort_rule(actions: Value) -> Value {
        json!({"rules": [{
            "id": "sort-known",
            "trigger": "messageReceived",
            "conditions": [{"type": "address", "anyOf": [ADDRESS]}],
            "actions": actions
        }]})
    }

    fn write(phone: &Phone, rules: Value, at_ms: i64) {
        let set: peppy_phone_rules::RuleSet = serde_json::from_value(rules).unwrap();
        phone
            .client
            .set_phone_rule_set(phone.device, PLUGIN, "Rules", &set, at_ms)
            .unwrap();
    }

    fn capture(phone: &Phone, body: &str, provider: &str) -> ConversationId {
        phone
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: ADDRESS.into(),
                body: body.into(),
                provider_message_id: Some(provider.into()),
                imported: false,
            })
            .unwrap()
            .conversation_id
    }

    /// One phone with `archive`, `pin`, `markSeen` and `recordMatch` for a fresh incoming message
    /// from `ADDRESS`, and a first pass that starts the cursor before the message arrives.
    fn armed() -> (Phone, ConversationId) {
        let phone = phone();
        assert!(phone.client.publish_phone_rules_capability(now()).unwrap());
        write(
            &phone,
            sort_rule(json!(["archive", "pin", "markSeen", "recordMatch"])),
            now(),
        );
        phone.client.run_phone_rules(now(), 0).unwrap();
        let conversation = capture(&phone, "held for the pass", "held-for-pass");
        (phone, conversation)
    }

    /// Runs the message pass with `between` at the planning boundary.
    fn pass_with(phone: &Phone, between: impl FnOnce(&Client)) -> PhoneRulesPassReport {
        let mut report = PhoneRulesPassReport::default();
        phone
            .client
            .pass_messages_with(now(), &mut report, between)
            .unwrap();
        report
    }

    fn stored_count(phone: &Phone, sql: &str) -> i64 {
        let store = phone.client.lock().unwrap();
        store.conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn organised(phone: &Phone) -> i64 {
        stored_count(
            phone,
            "SELECT COALESCE(SUM(organized),0) FROM phone_rule_counts",
        )
    }

    fn matches(phone: &Phone) -> i64 {
        stored_count(phone, "SELECT COUNT(*) FROM phone_rule_matches")
    }

    fn effects(phone: &Phone, conversation: ConversationId) -> (ConversationFolder, bool, bool) {
        let (pinned, folder) = phone.client.conversation_pin_state(conversation).unwrap();
        let seen = {
            let store = phone.client.lock().unwrap();
            store
                .conn
                .query_row(
                    "SELECT seen FROM messages WHERE effective_conversation_id=?",
                    [conversation.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
        };
        (folder, pinned, seen)
    }

    /// A stale plan changes nothing: no effect, no count, no match, and no later pass applies the
    /// rules that have stopped being active to the same messages.
    fn assert_stale_plan_applies_nothing(phone: &Phone, conversation: ConversationId) {
        assert_eq!(
            effects(phone, conversation),
            (ConversationFolder::Inbox, false, false)
        );
        assert_eq!((organised(phone), matches(phone)), (0, 0));
    }

    #[test]
    fn master_switch_off_between_plan_and_apply_applies_nothing() {
        let (phone, conversation) = armed();
        let report = pass_with(&phone, |client| {
            client.set_phone_rules_master_enabled(false).unwrap()
        });
        assert_eq!(report.messages_matched, 0);
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn entry_switch_off_between_plan_and_apply_applies_nothing() {
        let (phone, conversation) = armed();
        pass_with(&phone, |client| {
            client
                .set_phone_rule_entry_enabled(PLUGIN, phone.device, false)
                .unwrap()
        });
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn withdrawal_between_plan_and_apply_applies_nothing() {
        let (phone, conversation) = armed();
        pass_with(&phone, |client| {
            client
                .withdraw_phone_rule_set(phone.device, PLUGIN, now())
                .unwrap();
        });
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn invalid_replacement_between_plan_and_apply_applies_nothing() {
        let (phone, conversation) = armed();
        pass_with(&phone, |client| {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "UPDATE phone_rule_sets SET valid=0,logical_revision=logical_revision+1 WHERE plugin_id=?",
                    [PLUGIN],
                )
                .unwrap();
        });
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn newer_valid_revision_between_plan_and_apply_applies_nothing_for_the_old_one() {
        let (phone, conversation) = armed();
        pass_with(&phone, |client| {
            let set: peppy_phone_rules::RuleSet = serde_json::from_value(json!({"rules": [{
                "id": "sort-renewed",
                "trigger": "messageReceived",
                "conditions": [{"type": "address", "anyOf": [ADDRESS]}],
                "actions": ["archive", "pin", "markSeen", "recordMatch"]
            }]}))
            .unwrap();
            client
                .set_phone_rule_set(phone.device, PLUGIN, "Rules", &set, now() + 1_000)
                .unwrap();
        });
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn unchanged_plan_applies_every_effect_and_outcome_exactly_once() {
        let (phone, conversation) = armed();
        let report = pass_with(&phone, |_| ());
        assert_eq!(report.messages_matched, 1);
        assert_eq!(
            effects(&phone, conversation),
            (ConversationFolder::Archived, true, true)
        );
        assert_eq!((organised(&phone), matches(&phone)), (1, 1));

        let again = phone.client.run_phone_rules(now(), 0).unwrap();
        assert_eq!(again.messages_matched, 0);
        assert_eq!((organised(&phone), matches(&phone)), (1, 1));
    }

    #[test]
    fn a_stale_plan_does_not_fire_for_the_same_messages_after_the_rule_returns() {
        let (phone, conversation) = armed();
        pass_with(&phone, |client| {
            client.set_phone_rules_master_enabled(false).unwrap()
        });
        phone.client.set_phone_rules_master_enabled(true).unwrap();
        phone.client.run_phone_rules(now(), 0).unwrap();
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    const OTHER_ADDRESS: &str = "+15555550199";

    fn two_senders_rule() -> Value {
        json!({"rules": [{
            "id": "sort-known",
            "trigger": "messageReceived",
            "conditions": [{"type": "address", "anyOf": [ADDRESS, OTHER_ADDRESS]}],
            "actions": ["archive", "recordMatch"]
        }]})
    }

    /// A phone with one archiving rule for two senders, its cursor set, and one message from each.
    fn two_messages() -> (Phone, ConversationId, ConversationId) {
        let phone = phone();
        assert!(phone.client.publish_phone_rules_capability(now()).unwrap());
        write(&phone, two_senders_rule(), now());
        phone.client.run_phone_rules(now(), 0).unwrap();
        let first = capture(&phone, "first", "two-first");
        let second = phone
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: OTHER_ADDRESS.into(),
                body: "second".into(),
                provider_message_id: Some("two-second".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        (phone, first, second)
    }

    fn durable_cursor(phone: &Phone) -> i64 {
        let store = phone.client.lock().unwrap();
        crate::phone_rules::bookkeeping::stored_cursor(&store.conn, messages::CURSOR_KEY)
            .unwrap()
            .unwrap()
    }

    fn folder_of(phone: &Phone, conversation: ConversationId) -> ConversationFolder {
        phone.client.conversation_pin_state(conversation).unwrap().1
    }

    #[test]
    fn a_candidate_that_fails_leaves_its_predecessors_committed_and_the_cursor_at_them() {
        let (phone, first, second) = two_messages();
        phone
            .client
            .lock()
            .unwrap()
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_second BEFORE UPDATE ON phone_rule_counts WHEN NEW.organized = 2 \
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
            )
            .unwrap();
        let baseline = durable_cursor(&phone);
        let mut report = PhoneRulesPassReport::default();
        assert!(
            phone
                .client
                .pass_messages_with(now(), &mut report, |_| ())
                .is_err()
        );

        assert_eq!(folder_of(&phone, first), ConversationFolder::Archived);
        assert_eq!(folder_of(&phone, second), ConversationFolder::Inbox);
        assert_ne!(durable_cursor(&phone), baseline);
        assert_eq!(organised(&phone), 1);
    }

    #[test]
    fn a_retry_after_a_failed_candidate_does_not_act_on_the_committed_one_again() {
        let (phone, first, second) = two_messages();
        phone
            .client
            .lock()
            .unwrap()
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_second BEFORE UPDATE ON phone_rule_counts WHEN NEW.organized = 2 \
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
            )
            .unwrap();
        let mut report = PhoneRulesPassReport::default();
        assert!(
            phone
                .client
                .pass_messages_with(now(), &mut report, |_| ())
                .is_err()
        );
        phone
            .client
            .lock()
            .unwrap()
            .conn
            .execute_batch("DROP TRIGGER fail_second;")
            .unwrap();
        phone
            .client
            .set_conversation_folder(first, ConversationFolder::Inbox)
            .unwrap();

        phone.client.run_phone_rules(now(), 0).unwrap();

        assert_eq!(folder_of(&phone, first), ConversationFolder::Inbox);
        assert_eq!(folder_of(&phone, second), ConversationFolder::Archived);
        assert_eq!(organised(&phone), 2);
    }

    #[test]
    fn an_overlapping_plan_acts_on_each_message_once_even_after_the_user_moves_one_back() {
        let (phone, first, second) = two_messages();
        let mut report = PhoneRulesPassReport::default();
        phone
            .client
            .pass_messages_with(now(), &mut report, |client| {
                client.run_phone_rules(now(), 0).unwrap();
                client
                    .set_conversation_folder(first, ConversationFolder::Inbox)
                    .unwrap();
            })
            .unwrap();

        assert_eq!(folder_of(&phone, first), ConversationFolder::Inbox);
        assert_eq!(folder_of(&phone, second), ConversationFolder::Archived);
        assert_eq!((organised(&phone), matches(&phone)), (2, 2));
    }

    /// Fifteen valid entries that sort before the armed rules' entry and never match.
    fn crowd(phone: &Phone) {
        for n in 0..15 {
            let set: peppy_phone_rules::RuleSet = serde_json::from_value(json!({"rules": [{
                "id": "elsewhere",
                "trigger": "messageReceived",
                "conditions": [{"type": "address", "anyOf": ["+15555550198"]}],
                "actions": ["archive"]
            }]}))
            .unwrap();
            phone
                .client
                .set_phone_rule_set(
                    phone.device,
                    &format!("dev.peppy.aa{n:02}"),
                    "Others",
                    &set,
                    now(),
                )
                .unwrap();
        }
    }

    fn write_newer_entry(phone: &Phone, plugin: &str, rules: Value) {
        let set: peppy_phone_rules::RuleSet = serde_json::from_value(rules).unwrap();
        phone
            .client
            .set_phone_rule_set(phone.device, plugin, "Displacing", &set, now())
            .unwrap();
    }

    #[test]
    fn a_same_revision_higher_sequence_replacement_between_plan_and_apply_applies_nothing() {
        let (phone, conversation) = armed();
        pass_with(&phone, |client| {
            let store = client.lock().unwrap();
            let (revision, sequence): (i64, i64) = store
                .conn
                .query_row(
                    "SELECT logical_revision,producer_sequence FROM phone_rule_sets WHERE plugin_id=?",
                    [PLUGIN],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            let epoch = store.active_epoch.unwrap();
            let replacement = crate::PrivatePayload::PhoneRuleSet(
                crate::phone_rules::payload::PhoneRuleSetRecord {
                    gateway_device_id: phone.device,
                    plugin_id: PLUGIN.into(),
                    plugin_name: "Rules".into(),
                    writer_device_id: phone.device,
                    logical_revision: revision as u64,
                    withdrawn: false,
                    rule_set: json!({"rules": [{
                        "id": "sort-replacement",
                        "trigger": "messageReceived",
                        "conditions": [{"type": "address", "anyOf": [ADDRESS]}],
                        "actions": ["archive", "pin", "markSeen", "recordMatch"]
                    }]}),
                },
            );
            crate::phone_rules::apply::record(
                &store.conn,
                &replacement,
                phone.device,
                sequence + 1,
                epoch,
            )
            .unwrap();
        });
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn an_entry_displaced_from_the_top_sixteen_between_plan_and_apply_applies_nothing() {
        let phone = phone();
        assert!(phone.client.publish_phone_rules_capability(now()).unwrap());
        crowd(&phone);
        write(
            &phone,
            sort_rule(json!(["archive", "pin", "markSeen", "recordMatch"])),
            now(),
        );
        phone.client.run_phone_rules(now(), 0).unwrap();
        let conversation = capture(&phone, "displaced", "displaced");

        pass_with(&phone, |_| {
            write_newer_entry(
                &phone,
                "dev.peppy.a-new",
                json!({"rules": [{
                    "id": "elsewhere",
                    "trigger": "messageReceived",
                    "conditions": [{"type": "address", "anyOf": ["+15555550197"]}],
                    "actions": ["archive"]
                }]}),
            );
        });
        assert_stale_plan_applies_nothing(&phone, conversation);
    }

    #[test]
    fn a_pin_planned_for_a_merged_conversation_lands_on_the_survivor() {
        let phone = phone();
        assert!(phone.client.publish_phone_rules_capability(now()).unwrap());
        write(&phone, sort_rule(json!(["archive", "pin"])), now());
        phone.client.run_phone_rules(now(), 0).unwrap();
        let source = capture(&phone, "merged away", "merged-away");
        let survivor = phone
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: OTHER_ADDRESS.into(),
                body: "survivor".into(),
                provider_message_id: Some("survivor".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;

        pass_with(&phone, |client| {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
                    [source.to_string(), survivor.to_string()],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "UPDATE messages SET effective_conversation_id=? WHERE effective_conversation_id=?",
                    [survivor.to_string(), source.to_string()],
                )
                .unwrap();
        });

        let (pinned, folder) = phone.client.conversation_pin_state(survivor).unwrap();
        assert!(pinned);
        assert_eq!(folder, ConversationFolder::Archived);
    }
}
