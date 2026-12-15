//! The message pass for `messageReceived` rules. Planning reads a bounded run of captured
//! messages under the store lock. Each candidate is then applied under one later lock hold, in one
//! transaction: the matches still in force are re-read, their effects run, and their outcome is
//! recorded. Effects and outcome therefore commit together, and a stale match leaves no trace.

use super::bookkeeping::{
    Counter, MatchSpec, Subject, advance_cursor, bump, publish_match, stored_cursor, utc_day,
};
use super::evaluate::{
    MESSAGE_BATCH, MESSAGE_FRESHNESS_MS, MESSAGE_SCAN_ROWS, RuleRef, active_entries,
    active_identities, utc_offset,
};
use super::gateway::PhoneRulesPassReport;
use crate::conversation_folders::{archive_in, ensure_keys};
use crate::conversation_merge;
use crate::conversation_pinning::{pinned_in, set_pinned_in};
use crate::{
    Client, ConversationId, Ctx, DeviceId, Direction, Error, MessageId, MessagePayload, Transport,
    decode, one_time_code, parse,
};
use peppy_phone_rules::{
    Action, MessageFacts, PhoneFacts, RuleTransport, Trigger, local_time, rule_matches,
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

pub(crate) const CURSOR_KEY: &str = "phone_rules_message_cursor";

/// One rule that matched a candidate message, with the effects it asks for in order.
#[derive(Clone)]
pub(crate) struct EntryMatch {
    pub(crate) rule: RuleRef,
    pub(crate) revision: u64,
    pub(crate) sequence: i64,
    pub(crate) effects: Vec<Action>,
}

/// A candidate message and every rule that matched it.
pub(crate) struct Planned {
    pub(crate) local_order: i64,
    pub(crate) message_id: MessageId,
    pub(crate) conversation_id: ConversationId,
    pub(crate) matches: Vec<EntryMatch>,
}

/// What one call will do: matched candidates in order, and where the scan stopped.
pub(crate) struct Plan {
    pub(crate) planned: Vec<Planned>,
    pub(crate) scan_end: i64,
    pub(crate) scanned: u32,
    pub(crate) more: bool,
}

impl Plan {
    fn at(position: i64) -> Self {
        Self {
            planned: Vec::new(),
            scan_end: position,
            scanned: 0,
            more: false,
        }
    }
}

/// The effects of one match, with the names of the ones that changed state.
struct Applied {
    pub(crate) rule: RuleRef,
    pub(crate) changed: Vec<&'static str>,
}

struct Row {
    local_order: i64,
    id: String,
    conversation: String,
    source_device: String,
    sort_at_ms: i64,
    payload: String,
}

fn latest_order(conn: &Connection) -> Result<i64, Error> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(local_order),0) FROM messages",
        [],
        |row| row.get(0),
    )?)
}

fn row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        local_order: row.get(0)?,
        id: row.get(1)?,
        conversation: row.get(2)?,
        source_device: row.get(3)?,
        sort_at_ms: row.get(4)?,
        payload: row.get(5)?,
    })
}

/// Plans one call. With no cursor, or no active message rule, the cursor moves to the newest
/// message and nothing fires. Rows are streamed: the scan stops at `MESSAGE_BATCH` candidates or
/// `MESSAGE_SCAN_ROWS` rows, so no payload beyond that point is copied or decoded.
pub(crate) fn plan(conn: &Connection, device: DeviceId, now_ms: i64) -> Result<Plan, Error> {
    let newest = latest_order(conn)?;
    let Some(cursor) = stored_cursor(conn, CURSOR_KEY)? else {
        return Ok(Plan::at(newest));
    };
    let entries = active_entries(conn, device)?;
    let has_message_rules = entries.iter().any(|entry| {
        entry
            .rules
            .rules
            .iter()
            .any(|rule| rule.trigger == Trigger::MessageReceived)
    });
    if !has_message_rules {
        return Ok(Plan::at(newest));
    }
    let phone = PhoneFacts {
        local_time: utc_offset(conn)?.map(|offset| local_time(now_ms, offset)),
    };
    let mut statement = conn.prepare(
        "SELECT local_order,id,effective_conversation_id,source_device_id,sort_at_ms,payload \
         FROM messages WHERE local_order>?1 ORDER BY local_order LIMIT ?2",
    )?;
    let rows = statement.query_map(params![cursor, MESSAGE_SCAN_ROWS as i64], row_from)?;
    let mut plan = Plan::at(cursor);
    let mut candidates = 0;
    for row in rows {
        let row = row?;
        if candidates == MESSAGE_BATCH {
            plan.more = true;
            break;
        }
        plan.scan_end = row.local_order;
        plan.scanned += 1;
        if let Some(message) = candidate_message(&row, device, now_ms)? {
            candidates += 1;
            if let Some(planned) = matched(&row, message, &entries, &phone)? {
                plan.planned.push(planned);
            }
        }
    }
    plan.more |= plan.scanned as usize == MESSAGE_SCAN_ROWS;
    Ok(plan)
}

/// The decoded message when a row is a candidate: captured by this device, fresh, incoming and not
/// imported. Codes and rule matching come after this, so they never shrink the batch.
fn candidate_message(
    row: &Row,
    device: DeviceId,
    now_ms: i64,
) -> Result<Option<MessagePayload>, Error> {
    if row.source_device != device.to_string()
        || now_ms.abs_diff(row.sort_at_ms) > MESSAGE_FRESHNESS_MS as u64
    {
        return Ok(None);
    }
    let message: MessagePayload = decode(row.payload.as_bytes())?;
    if message.direction != Direction::Incoming || message.imported {
        return Ok(None);
    }
    Ok(Some(message))
}

/// The rules that match a candidate message. A message with a one-time code never matches.
fn matched(
    row: &Row,
    message: MessagePayload,
    entries: &[super::evaluate::ActiveEntry],
    phone: &PhoneFacts,
) -> Result<Option<Planned>, Error> {
    if one_time_code::detect(&message.body).is_some() {
        return Ok(None);
    }
    let addresses: Vec<&str> = message.sender_address.as_deref().into_iter().collect();
    let facts = MessageFacts {
        trigger: Trigger::MessageReceived,
        addresses: &addresses,
        body: &message.body,
        transport: rule_transport(message.transport),
    };
    let matches = entry_matches(entries, &facts, phone);
    if matches.is_empty() {
        return Ok(None);
    }
    Ok(Some(Planned {
        local_order: row.local_order,
        message_id: parse(&row.id)?,
        conversation_id: parse(&row.conversation)?,
        matches,
    }))
}

fn entry_matches(
    entries: &[super::evaluate::ActiveEntry],
    facts: &MessageFacts<'_>,
    phone: &PhoneFacts,
) -> Vec<EntryMatch> {
    entries
        .iter()
        .flat_map(|entry| {
            entry
                .rules
                .rules
                .iter()
                .filter(|rule| rule_matches(rule, facts, phone))
                .map(|rule| EntryMatch {
                    rule: RuleRef {
                        plugin_id: entry.plugin_id.clone(),
                        writer_device_id: entry.writer,
                        rule_id: rule.id.clone(),
                        records_match: rule.actions.contains(&Action::RecordMatch),
                    },
                    revision: entry.revision,
                    sequence: entry.sequence,
                    effects: rule.actions.iter().copied().filter(is_effect).collect(),
                })
        })
        .collect()
}

fn is_effect(action: &Action) -> bool {
    matches!(action, Action::Archive | Action::Pin | Action::MarkSeen)
}

fn rule_transport(transport: Transport) -> RuleTransport {
    match transport {
        Transport::Sms => RuleTransport::Sms,
        Transport::Mms => RuleTransport::Mms,
        Transport::Rcs => RuleTransport::Rcs,
    }
}

fn outcome_name(action: Action) -> &'static str {
    match action {
        Action::Archive => "archived",
        Action::Pin => "pinned",
        _ => "seen",
    }
}

/// A missing message or conversation, or a folder the rule may not change, is not an error: the
/// effect simply does not apply. Locked keys and storage failures still stop the pass.
fn tolerate(result: Result<bool, Error>) -> Result<bool, Error> {
    match result {
        Err(Error::NotFound | Error::InvalidRequest(_)) => Ok(false),
        other => other,
    }
}

impl Client {
    /// Applies one candidate under one lock hold, in one transaction, and advances the durable
    /// cursor past it in the same transaction. A candidate the cursor has already passed is skipped,
    /// so an overlapping or retried plan cannot act on it twice. A failing candidate commits nothing
    /// and leaves the cursor where it was. Stops with `KeysUnavailable` when the store is locked.
    pub(crate) fn apply_candidate(
        &self,
        planned: &Planned,
        now_ms: i64,
        report: &mut PhoneRulesPassReport,
    ) -> Result<(), Error> {
        let mut guard = self.lock()?;
        let (conn, ctx) = guard.parts();
        ensure_keys(&ctx)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if stored_cursor(&tx, CURSOR_KEY)?.is_some_and(|passed| planned.local_order <= passed) {
            return Ok(());
        }
        let matches = current_matches(&tx, ctx.device_id, &planned.matches)?;
        if !matches.is_empty() {
            let current = Planned {
                local_order: planned.local_order,
                message_id: planned.message_id,
                conversation_id: planned.conversation_id,
                matches,
            };
            report.messages_matched += 1;
            let applied = apply_effects(&tx, &ctx, &current)?;
            let (published, changed) = record_outcome(&tx, &ctx, &current, &applied, now_ms)?;
            report.records_published += published;
            report.progressed |= changed || published > 0;
        }
        advance_cursor(&tx, CURSOR_KEY, planned.local_order)?;
        tx.commit()?;
        Ok(())
    }
}

/// The matches whose entry is still the same winning document and still inside the active set the
/// plan used: the same entry at the same logical revision and producer sequence, among the first
/// `MAX_ACTIVE_ENTRIES` eligible rows. One metadata read; no rule JSON is parsed.
fn current_matches(
    conn: &Connection,
    gateway: DeviceId,
    matches: &[EntryMatch],
) -> Result<Vec<EntryMatch>, Error> {
    let identities = active_identities(conn, gateway)?;
    Ok(matches
        .iter()
        .filter(|entry| {
            identities.iter().any(|identity| {
                identity.plugin_id == entry.rule.plugin_id
                    && identity.writer == entry.rule.writer_device_id.to_string()
                    && u64::try_from(identity.revision).ok() == Some(entry.revision)
                    && identity.sequence == entry.sequence
            })
        })
        .cloned()
        .collect())
}

/// Applies every match's effects for one candidate, in rule order. Each effect runs once per
/// candidate: a second rule that asks for it reports the same outcome as the first.
fn apply_effects(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    planned: &Planned,
) -> Result<Vec<Applied>, Error> {
    let mut results: Vec<(Action, bool)> = Vec::new();
    let mut applied = Vec::with_capacity(planned.matches.len());
    for entry in &planned.matches {
        let mut changed = Vec::new();
        for effect in &entry.effects {
            let done = match results.iter().find(|(seen, _)| seen == effect) {
                Some((_, done)) => *done,
                None => {
                    let done = apply_effect(tx, ctx, *effect, planned)?;
                    results.push((*effect, done));
                    done
                }
            };
            if done {
                changed.push(outcome_name(*effect));
            }
        }
        applied.push(Applied {
            rule: entry.rule.clone(),
            changed,
        });
    }
    Ok(applied)
}

fn apply_effect(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    effect: Action,
    planned: &Planned,
) -> Result<bool, Error> {
    let conversation = planned.conversation_id;
    match effect {
        Action::Archive => tolerate(archive_in(tx, ctx, conversation)),
        Action::Pin => tolerate(pin_unpinned(tx, ctx, conversation)),
        Action::MarkSeen => tolerate(Client::mark_seen_in(
            tx,
            ctx,
            planned.message_id,
            crate::rcs_read::ReadOrigin::Rule,
        )),
        _ => Ok(false),
    }
}

/// Pins the conversation's current survivor, as archive does: a thread merged after planning is
/// pinned where its messages now live.
fn pin_unpinned(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    conversation: ConversationId,
) -> Result<bool, Error> {
    let survivor = conversation_merge::survivor(tx, conversation)?;
    if pinned_in(tx, survivor)? {
        return Ok(false);
    }
    set_pinned_in(tx, ctx, survivor, true)?;
    Ok(true)
}

/// Writes one candidate's outcome: organised counts once per entry that changed something, and
/// match records for rules that ask for them. Caller holds the store lock and the transaction.
fn record_outcome(
    conn: &Connection,
    ctx: &Ctx,
    planned: &Planned,
    applied: &[Applied],
    now_ms: i64,
) -> Result<(u32, bool), Error> {
    let day = utc_day(now_ms);
    let mut organised: Vec<&RuleRef> = Vec::new();
    for item in applied {
        if !item.changed.is_empty()
            && !organised.iter().any(|seen| {
                seen.plugin_id == item.rule.plugin_id
                    && seen.writer_device_id == item.rule.writer_device_id
            })
        {
            organised.push(&item.rule);
        }
    }
    for rule in &organised {
        bump(conn, rule, day, Counter::Organized)?;
    }
    let mut published = 0;
    for item in applied.iter().filter(|item| item.rule.records_match) {
        let outcomes = if item.changed.is_empty() {
            vec!["recorded".to_owned()]
        } else {
            item.changed.iter().map(|name| (*name).to_owned()).collect()
        };
        let spec = MatchSpec {
            rule: &item.rule,
            trigger: "messageReceived",
            outcomes,
            subject: Subject::Message(planned.message_id),
        };
        if publish_match(conn, ctx, spec, now_ms)? {
            published += 1;
        }
    }
    let changed_any = applied.iter().any(|item| !item.changed.is_empty());
    Ok((published, changed_any))
}
