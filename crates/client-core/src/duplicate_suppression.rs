use crate::{Direction, Error, MessageId, MessagePayload, Transport, conversation_match};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::{HashMap, HashSet};

pub(crate) const VISIBLE_MESSAGE_SQL_M: &str = "NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id=m.id AND x.state='confirmed') AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id)";

pub(crate) fn visible_message_sql(alias: &str) -> String {
    format!(
        "NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id={alias}.id AND x.state='confirmed') AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id={alias}.id)"
    )
}

pub(crate) fn not_suppressed_sql(id_expr: &str) -> String {
    format!(
        "NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id={id_expr})"
    )
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS suppressed_duplicate_messages(message_id TEXT PRIMARY KEY, canonical_message_id TEXT NOT NULL, effective_conversation_id TEXT NOT NULL, seen_by_suppression INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS suppressed_duplicate_messages_effective ON suppressed_duplicate_messages(effective_conversation_id, message_id);
         CREATE INDEX IF NOT EXISTS suppressed_duplicate_messages_canonical ON suppressed_duplicate_messages(canonical_message_id);
         CREATE TABLE IF NOT EXISTS duplicate_suppression_dirty(effective_conversation_id TEXT PRIMARY KEY NOT NULL);",
    )?;
    crate::add_column_if_missing(
        conn,
        "suppressed_duplicate_messages",
        "seen_by_suppression INTEGER NOT NULL DEFAULT 0",
    )?;
    install_delete_trigger(conn)?;
    let has_merges = conversation_match::table_exists(conn, "conversation_merges")?;
    if has_merges {
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS duplicate_suppression_dirty_merges_insert AFTER INSERT ON conversation_merges BEGIN
               INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id)
               SELECT NEW.target_id
               WHERE EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id = NEW.target_id)
                  OR EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE effective_conversation_id = NEW.target_id);
             END;
             CREATE TRIGGER IF NOT EXISTS duplicate_suppression_dirty_merges_update AFTER UPDATE ON conversation_merges BEGIN
               INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id)
               SELECT OLD.target_id
               WHERE EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE effective_conversation_id = OLD.target_id)
                  OR EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd JOIN messages m ON m.id = sd.message_id WHERE m.effective_conversation_id = OLD.target_id)
                  OR (EXISTS(SELECT 1 FROM conversation_merges WHERE target_id = OLD.target_id) AND EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id = OLD.target_id));
               INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id)
               SELECT NEW.target_id
               WHERE EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id = NEW.target_id)
                  OR EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE effective_conversation_id = NEW.target_id);
             END;
             CREATE TRIGGER IF NOT EXISTS duplicate_suppression_dirty_merges_delete AFTER DELETE ON conversation_merges BEGIN
               INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id)
               SELECT OLD.target_id
               WHERE EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE effective_conversation_id = OLD.target_id)
                  OR EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd JOIN messages m ON m.id = sd.message_id WHERE m.effective_conversation_id = OLD.target_id)
                  OR (EXISTS(SELECT 1 FROM conversation_merges WHERE target_id = OLD.target_id) AND EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id = OLD.target_id));
               INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id)
               SELECT OLD.source_id
               WHERE EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE effective_conversation_id = OLD.source_id)
                  OR EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd JOIN messages m ON m.id = sd.message_id WHERE m.effective_conversation_id = OLD.source_id)
                  OR (EXISTS(SELECT 1 FROM conversation_merges WHERE target_id = OLD.source_id) AND EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id = OLD.source_id));
             END;",
        )?;
    }
    if crate::get_meta(conn, "duplicate_suppression_v1")?.as_deref() != Some("1") {
        if has_merges
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_merges)",
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            conn.execute("INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id) SELECT DISTINCT cm.target_id FROM conversation_merges cm WHERE EXISTS(SELECT 1 FROM messages m WHERE m.effective_conversation_id = cm.target_id)", [])?;
        }
        crate::set_meta(conn, "duplicate_suppression_v1", "1")?;
    }
    Ok(())
}

/// Installs the delete trigger on `messages`. Deleting a canonical RCS message restores `seen` on
/// twins that suppression had marked seen, unless the user marked them seen remotely, then drops
/// their suppression rows. A trigger from an older build lacks the restore, so it is replaced.
fn install_delete_trigger(conn: &Connection) -> Result<(), Error> {
    let outdated_delete_trigger: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='suppressed_duplicate_messages_delete' AND instr(COALESCE(sql,''),'seen_by_suppression')=0)",
        [],
        |r| r.get(0),
    )?;
    if outdated_delete_trigger {
        conn.execute_batch("DROP TRIGGER IF EXISTS suppressed_duplicate_messages_delete;")?;
    }
    let seen_guard = if conversation_match::table_exists(conn, "seen_messages")? {
        " AND NOT EXISTS(SELECT 1 FROM seen_messages sm WHERE sm.id = messages.id)"
    } else {
        ""
    };
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS suppressed_duplicate_messages_delete AFTER DELETE ON messages BEGIN
           UPDATE messages SET seen = 0
           WHERE id IN (
             SELECT message_id FROM suppressed_duplicate_messages
             WHERE seen_by_suppression = 1 AND canonical_message_id = OLD.id
           ){seen_guard};
           DELETE FROM suppressed_duplicate_messages WHERE message_id = OLD.id OR canonical_message_id = OLD.id;
         END;"
    ))?;
    Ok(())
}

pub(crate) fn enqueue_dirty(
    conn: &Connection,
    effective_conversation_id: &str,
) -> Result<(), Error> {
    conn.execute(
        "INSERT OR IGNORE INTO duplicate_suppression_dirty(effective_conversation_id)
         SELECT ?1
         WHERE EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE effective_conversation_id = ?1)
            OR EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd JOIN messages m ON m.id = sd.message_id WHERE m.effective_conversation_id = ?1)
            OR (
                EXISTS(SELECT 1 FROM conversation_merges WHERE target_id = ?1)
                AND EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id = ?1)
            )",
        [effective_conversation_id],
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn is_suppressed(conn: &Connection, message_id: MessageId) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM suppressed_duplicate_messages WHERE message_id=?1)",
        [message_id.to_string()],
        |r| r.get(0),
    )?)
}

pub(crate) fn cascade_seen(
    conn: &Connection,
    canonical_message_id: MessageId,
) -> Result<(), Error> {
    let canonical = canonical_message_id.to_string();
    conn.execute(
        "UPDATE suppressed_duplicate_messages SET seen_by_suppression = 1
         WHERE canonical_message_id = ?1
           AND message_id IN (SELECT id FROM messages WHERE seen = 0)",
        [&canonical],
    )?;
    conn.execute("UPDATE messages SET seen=1 WHERE seen=0 AND id IN (SELECT message_id FROM suppressed_duplicate_messages WHERE canonical_message_id=?1)", [&canonical])?;
    Ok(())
}

/// Clears `seen` on messages whose read state came from suppression (`seen_by_suppression`) and
/// that the user has not marked seen remotely, for the suppression rows matching `filter_sql`.
/// Call before deleting those rows so the twin becomes unread again.
fn restore_seen_where(
    conn: &Connection,
    filter_sql: &str,
    params: impl rusqlite::Params,
) -> Result<(), Error> {
    let not_seen_remotely = if conversation_match::table_exists(conn, "seen_messages")? {
        " AND NOT EXISTS(SELECT 1 FROM seen_messages sm WHERE sm.id = messages.id)"
    } else {
        ""
    };
    conn.execute(
        &format!(
            "UPDATE messages SET seen = 0
             WHERE id IN (
                 SELECT message_id FROM suppressed_duplicate_messages
                 WHERE seen_by_suppression = 1 AND ({filter_sql})
             ){not_seen_remotely}"
        ),
        params,
    )?;
    Ok(())
}

struct Candidate {
    id: String,
    conversation_id: String,
    payload: MessagePayload,
    ts: i64,
    seen: bool,
    sender: Option<String>,
}

/// Largest timestamp gap between an RCS message and its MMS twin.
const DUPLICATE_WINDOW_MS: i64 = 120_000;

/// Restricts a `messages m` query bound to `?1` (the effective conversation) to rows that still
/// belong to that thread, excluding rows whose source conversation was unmerged.
const MEMBER_MESSAGE_SQL: &str = "(m.conversation_id = ?1 OR EXISTS(SELECT 1 FROM conversation_merges cm WHERE cm.source_id = m.conversation_id AND cm.target_id = ?1))";

/// Tables whose rows bind a message to RCS media. A message with such a row is never a twin.
const MEDIA_BOUND_TABLES: [&str; 3] = [
    "rcs_media_receive",
    "rcs_media_send_status",
    "pending_rcs_media_states",
];

/// SQL predicate that is true when `id_expr` names a message bound to attachments or RCS media.
/// Media tables absent from an older or minimal schema are skipped.
fn media_bound_sql(conn: &Connection, id_expr: &str) -> Result<String, Error> {
    let mut clauses = vec![format!(
        "EXISTS(SELECT 1 FROM message_attachments ma WHERE ma.message_id={id_expr})"
    )];
    for table in MEDIA_BOUND_TABLES {
        if conversation_match::table_exists(conn, table)? {
            clauses.push(format!(
                "EXISTS(SELECT 1 FROM {table} media WHERE media.message_id={id_expr})"
            ));
        }
    }
    Ok(clauses.join(" OR "))
}

fn reconcile_conversation(conn: &Connection, effective_conversation_id: &str) -> Result<(), Error> {
    restore_seen_where(
        conn,
        "effective_conversation_id = ?1 OR message_id IN (SELECT id FROM messages WHERE effective_conversation_id = ?1)",
        [effective_conversation_id],
    )?;
    conn.execute("DELETE FROM suppressed_duplicate_messages WHERE effective_conversation_id = ?1 OR message_id IN (SELECT id FROM messages WHERE effective_conversation_id = ?1)", [effective_conversation_id])?;
    if !has_merge(conn, effective_conversation_id)? {
        return Ok(());
    }
    let region = conversation_match::identity_region(conn)?;
    let media_bound = media_bound_sql(conn, "m.id")?;
    let mut statement = conn.prepare(&format!("SELECT m.id, m.conversation_id, m.payload, m.actual_sent_at_ms, m.seen FROM messages m WHERE m.effective_conversation_id = ?1 AND {MEMBER_MESSAGE_SQL} AND NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id = m.id AND x.state = 'confirmed') AND NOT ({media_bound})"))?;
    let rows = statement.query_map([effective_conversation_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, bool>(4)?,
        ))
    })?;
    let mut rcs = Vec::new();
    let mut mms = Vec::new();
    for row in rows {
        let (id, conversation_id, encoded, actual, seen) = row?;
        let Ok(payload) = crate::decode::<MessagePayload>(encoded.as_bytes()) else {
            continue;
        };
        if !payload.record.attachments.is_empty() || payload.body.is_empty() {
            continue;
        }
        if payload.transport != Transport::Rcs
            && (payload.transport != Transport::Mms
                || payload
                    .subject
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()))
        {
            continue;
        }
        let Some(ts) = actual
            .filter(|t| *t > 0)
            .or(payload.sent_at_ms.filter(|t| *t > 0))
        else {
            continue;
        };
        let sender = match payload.direction {
            Direction::Outgoing => None,
            Direction::Incoming => {
                let Some(address) = payload
                    .sender_address
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                Some(conversation_match::canonical_address(
                    address,
                    Some(&region),
                ))
            }
        };
        let transport = payload.transport;
        let candidate = Candidate {
            id,
            conversation_id,
            payload,
            ts,
            seen,
            sender,
        };
        if transport == Transport::Rcs {
            rcs.push(candidate);
        } else {
            mms.push(candidate);
        }
    }
    // Only candidates with the same sender and body can pair, so bucket MMS by that key and
    // sort each bucket by time so a candidate's in-window partners form a contiguous run.
    let mut mms_by_key: HashMap<(Option<String>, String), Vec<usize>> = HashMap::new();
    for (mi, m) in mms.iter().enumerate() {
        mms_by_key
            .entry((m.sender.clone(), m.payload.body.clone()))
            .or_default()
            .push(mi);
    }
    for bucket in mms_by_key.values_mut() {
        bucket.sort_unstable_by_key(|&mi| mms[mi].ts);
    }
    let mut pairs = Vec::new();
    for (ri, r) in rcs.iter().enumerate() {
        let Some(bucket) = mms_by_key.get(&(r.sender.clone(), r.payload.body.clone())) else {
            continue;
        };
        let min_ts = r.ts.saturating_sub(DUPLICATE_WINDOW_MS);
        let max_ts = r.ts.saturating_add(DUPLICATE_WINDOW_MS);
        let start = bucket.partition_point(|&mi| mms[mi].ts < min_ts);
        for &mi in &bucket[start..] {
            let m = &mms[mi];
            if m.ts > max_ts {
                break;
            }
            let diff = m.ts.abs_diff(r.ts);
            if m.conversation_id != r.conversation_id && m.payload.direction == r.payload.direction
            {
                pairs.push((diff, r.ts, r.id.as_str(), m.ts, m.id.as_str(), ri, mi));
            }
        }
    }
    pairs.sort_unstable();
    let mut used_rcs = HashSet::new();
    let mut used_mms = HashSet::new();
    for (_, _, _, _, _, ri, mi) in pairs {
        if used_rcs.contains(&ri) || used_mms.contains(&mi) {
            continue;
        }
        used_rcs.insert(ri);
        used_mms.insert(mi);
        let r = &rcs[ri];
        let m = &mms[mi];
        let marked_seen = r.seen && !m.seen;
        conn.execute("INSERT INTO suppressed_duplicate_messages(message_id, canonical_message_id, effective_conversation_id, seen_by_suppression) VALUES(?1, ?2, ?3, ?4)", params![m.id, r.id, effective_conversation_id, marked_seen])?;
        if marked_seen {
            conn.execute(
                "UPDATE messages SET seen = 1 WHERE id = ?1 AND seen = 0",
                [&m.id],
            )?;
        }
    }
    Ok(())
}

fn has_merge(conn: &Connection, id: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE target_id = ?1)",
        [id],
        |r| r.get(0),
    )?)
}

/// Cheap pre-filter for `on_message_inserted` and `may_have_twin`: only text RCS or MMS messages
/// without media, with a positive timestamp, and without an MMS subject can take part in a pair.
fn eligible_text_candidate(message: &MessagePayload) -> bool {
    matches!(message.transport, Transport::Rcs | Transport::Mms)
        && message.record.attachments.is_empty()
        && !message.body.is_empty()
        && message.sent_at_ms.is_some_and(|t| t > 0)
        && !(message.transport == Transport::Mms
            && message
                .subject
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()))
}

pub(crate) fn on_message_inserted(
    conn: &Connection,
    message: &MessagePayload,
) -> Result<(), Error> {
    if !eligible_text_candidate(message) {
        return Ok(());
    }
    let effective =
        crate::conversation_merge::survivor(conn, message.record.conversation_id)?.to_string();
    if !has_merge(conn, &effective)? {
        return Ok(());
    }
    if may_have_twin(conn, message, &effective)? {
        reconcile_conversation(conn, &effective)?;
        conn.execute(
            "DELETE FROM duplicate_suppression_dirty WHERE effective_conversation_id = ?1",
            [&effective],
        )?;
    }
    Ok(())
}

/// Cheap necessary condition for `message` to take part in a suppression pair: it is a text
/// RCS or MMS message without media, and a counterpart with the opposite transport and the same
/// body exists in another conversation of the same merged thread.
fn may_have_twin(
    conn: &Connection,
    message: &MessagePayload,
    effective: &str,
) -> Result<bool, Error> {
    if !eligible_text_candidate(message) {
        return Ok(false);
    }
    let message_id = message.record.message_id.to_string();
    let media_bound = media_bound_sql(conn, "?1")?;
    if conn.query_row(&format!("SELECT {media_bound}"), [&message_id], |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(false);
    }
    let Some(ts) = message.sent_at_ms.filter(|t| *t > 0) else {
        return Ok(false);
    };
    let min_ts = ts.saturating_sub(DUPLICATE_WINDOW_MS).max(1);
    let max_ts = ts.saturating_add(DUPLICATE_WINDOW_MS);
    let opposite = if message.transport == Transport::Rcs {
        "mms"
    } else {
        "rcs"
    };
    let conversation = message.record.conversation_id.to_string();
    if conn.query_row(
        &twin_in_window_sql(),
        params![
            effective,
            conversation,
            opposite,
            message.body,
            min_ts,
            max_ts
        ],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    Ok(conn.query_row(
        &twin_untimed_sql(),
        params![
            effective,
            conversation,
            opposite,
            message.body,
            min_ts,
            max_ts
        ],
        |r| r.get(0),
    )?)
}

/// Positive-timestamp twin lookup: a same-body counterpart inside the window, served by the
/// `messages_effective_chronological` range seek. Binds `?1` effective conversation, `?2` own
/// conversation, `?3` opposite transport, `?4` body, and `?5`..`?6` the window.
fn twin_in_window_sql() -> String {
    format!(
        "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.effective_conversation_id = ?1 AND m.actual_sent_at_ms BETWEEN ?5 AND ?6 AND {MEMBER_MESSAGE_SQL} AND m.conversation_id <> ?2 AND json_valid(m.payload) AND json_extract(m.payload, '$.transport') = ?3 AND json_extract(m.payload, '$.body') = ?4 LIMIT 1)"
    )
}

/// Fallback twin lookup for rows without a positive `actual_sent_at_ms`, which use the payload's
/// `sent_at_ms`. Same bindings as `twin_in_window_sql`.
fn twin_untimed_sql() -> String {
    format!(
        "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.effective_conversation_id = ?1 AND (m.actual_sent_at_ms IS NULL OR m.actual_sent_at_ms <= 0) AND {MEMBER_MESSAGE_SQL} AND m.conversation_id <> ?2 AND json_valid(m.payload) AND json_extract(m.payload, '$.transport') = ?3 AND json_extract(m.payload, '$.body') = ?4 AND COALESCE(json_extract(m.payload, '$.sent_at_ms'), 0) BETWEEN ?5 AND ?6 LIMIT 1)"
    )
}

/// Drops suppression pairs that involve a message of `message_id`, and queues the conversation
/// for reconciliation so a surviving partner may pair again. Call after media or attachment
/// bindings arrive for a message that may already be part of a pair.
pub(crate) fn invalidate_for_message(
    conn: &Connection,
    message_id: MessageId,
) -> Result<(), Error> {
    if !conversation_match::table_exists(conn, "suppressed_duplicate_messages")? {
        return Ok(());
    }
    let id = message_id.to_string();
    restore_seen_where(conn, "message_id = ?1 OR canonical_message_id = ?1", [&id])?;
    conn.execute(
        "DELETE FROM suppressed_duplicate_messages WHERE message_id = ?1 OR canonical_message_id = ?1",
        [&id],
    )?;
    if conn.changes() > 0 {
        let effective: Option<String> = conn
            .query_row(
                "SELECT effective_conversation_id FROM messages WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(effective) = effective {
            enqueue_dirty(conn, &effective)?;
        }
    }
    Ok(())
}

/// Removes every suppression pair that involves a message of the departed source conversation.
/// Pairs among the surviving conversations stay, and their dirty queue remains.
pub(crate) fn clear_for_source(
    conn: &Connection,
    source_conversation_id: &str,
) -> Result<(), Error> {
    if !conversation_match::table_exists(conn, "suppressed_duplicate_messages")? {
        return Ok(());
    }
    let source_filter = "message_id IN (SELECT id FROM messages WHERE conversation_id = ?1) OR canonical_message_id IN (SELECT id FROM messages WHERE conversation_id = ?1)";
    restore_seen_where(conn, source_filter, [source_conversation_id])?;
    conn.execute(
        &format!("DELETE FROM suppressed_duplicate_messages WHERE {source_filter}"),
        [source_conversation_id],
    )?;
    Ok(())
}

pub(crate) fn has_work(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM duplicate_suppression_dirty)",
        [],
        |r| r.get(0),
    )?)
}

pub(crate) fn reconcile_dirty(conn: &mut Connection, budget: usize) -> Result<bool, Error> {
    if !has_work(conn)? {
        return Ok(false);
    }
    for _ in 0..budget {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id: Option<String> = tx.query_row("SELECT effective_conversation_id FROM duplicate_suppression_dirty ORDER BY effective_conversation_id LIMIT 1", [], |r| r.get(0)).optional()?;
        let Some(id) = id else {
            tx.commit()?;
            break;
        };
        reconcile_conversation(&tx, &id)?;
        tx.execute(
            "DELETE FROM duplicate_suppression_dirty WHERE effective_conversation_id=?1",
            [&id],
        )?;
        tx.commit()?;
    }
    has_work(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AttachmentId, AttachmentReference, ConversationId, DeviceId, MessageRecord, SourceSequence,
    };

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE messages(id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, effective_conversation_id TEXT NOT NULL, payload TEXT NOT NULL, actual_sent_at_ms INTEGER, seen INTEGER NOT NULL);
             CREATE TABLE conversation_merges(source_id TEXT PRIMARY KEY, target_id TEXT NOT NULL);
             CREATE TABLE message_attachments(message_id TEXT NOT NULL);
             CREATE TABLE send_cancellations(message_id TEXT NOT NULL, state TEXT NOT NULL);
             CREATE TABLE banner_candidates(kind TEXT NOT NULL, id TEXT NOT NULL);
             CREATE TABLE seen_messages(id TEXT PRIMARY KEY);
             CREATE TABLE contact_books(body TEXT NOT NULL, forgotten INTEGER NOT NULL);",
        ).unwrap();
        initialize(&conn).unwrap();
        conn
    }

    fn message(transport: Transport, conversation: ConversationId, time: i64) -> MessagePayload {
        MessagePayload {
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: conversation,
                source_sequence: SourceSequence(1),
                attachments: vec![],
            },
            source_device_id: DeviceId::new(),
            provider_message_id: None,
            sender_address: Some("+15555550100".into()),
            recipients: vec![],
            subject: None,
            body: "ok".into(),
            reply_to: None,
            transport,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: false,
            sent_at_ms: Some(time),
            ordered_at_ms: None,
            mms_context: None,
        }
    }

    fn insert(conn: &Connection, effective: ConversationId, payload: &MessagePayload, seen: bool) {
        conn.execute("INSERT INTO messages(id, conversation_id, effective_conversation_id, payload, actual_sent_at_ms, seen) VALUES(?1,?2,?3,?4,?5,?6)",
            params![payload.record.message_id.to_string(), payload.record.conversation_id.to_string(), effective.to_string(), serde_json::to_string(payload).unwrap(), payload.sent_at_ms, seen]).unwrap();
    }

    fn merge(conn: &Connection, source: ConversationId, target: ConversationId) {
        conn.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?1,?2)",
            params![source.to_string(), target.to_string()],
        )
        .unwrap();
    }

    #[test]
    fn reconcile_skips_undecodable_payloads() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &mms, false);
        conn.execute(
            "INSERT INTO messages(id, conversation_id, effective_conversation_id, payload, actual_sent_at_ms, seen) VALUES('undecodable', ?1, ?1, '{}', NULL, 0)",
            [target.to_string()],
        )
        .unwrap();
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(is_suppressed(&conn, mms.record.message_id).unwrap());
    }

    #[test]
    fn empty_merge_does_not_enqueue_dirty() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        assert!(!has_work(&conn).unwrap());
    }

    #[test]
    fn repeated_same_conversation_is_not_suppressed() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, target, 200_000);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &mms, false);
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
    }

    #[test]
    fn matching_is_cross_conversation_one_to_one_and_deterministic() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let r1 = message(Transport::Rcs, target, 200_000);
        let r2 = message(Transport::Rcs, target, 200_000);
        let m1 = message(Transport::Mms, source, 320_000);
        let m2 = message(Transport::Mms, source, 320_000);
        let m3 = message(Transport::Mms, source, 320_000);
        for payload in [&r1, &r2, &m1, &m2, &m3] {
            insert(&conn, target, payload, false);
        }
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        let mut rids = [
            r1.record.message_id.to_string(),
            r2.record.message_id.to_string(),
        ];
        let mut mids = [
            m1.record.message_id.to_string(),
            m2.record.message_id.to_string(),
            m3.record.message_id.to_string(),
        ];
        rids.sort();
        mids.sort();
        let mut stmt = conn.prepare("SELECT message_id, canonical_message_id FROM suppressed_duplicate_messages ORDER BY message_id").unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (mids[0].clone(), rids[0].clone()),
                (mids[1].clone(), rids[1].clone())
            ]
        );
    }

    #[test]
    fn closest_pair_wins_before_earlier_timestamp_and_seen_propagates() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let early = message(Transport::Rcs, target, 200_000);
        let close = message(Transport::Rcs, target, 210_000);
        let twin = message(Transport::Mms, source, 209_999);
        insert(&conn, target, &early, false);
        insert(&conn, target, &close, true);
        insert(&conn, target, &twin, false);
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        let selected: String = conn
            .query_row(
                "SELECT canonical_message_id FROM suppressed_duplicate_messages WHERE message_id=?1",
                [twin.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(selected, close.record.message_id.to_string());
        assert!(
            conn.query_row(
                "SELECT seen FROM messages WHERE id=?1",
                [twin.record.message_id.to_string()],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM seen_messages", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn ineligible_media_subject_time_and_sender_are_not_suppressed() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        insert(&conn, target, &rcs, false);
        let mut attachment_record = message(Transport::Mms, source, 200_000);
        attachment_record
            .record
            .attachments
            .push(AttachmentReference {
                attachment_id: AttachmentId::new(),
                pending: false,
            });
        let attachment_row = message(Transport::Mms, source, 200_000);
        let mut subject = message(Transport::Mms, source, 200_000);
        subject.subject = Some("subject".into());
        let late = message(Transport::Mms, source, 320_001);
        let mut sender = message(Transport::Mms, source, 200_000);
        sender.sender_address = Some("+15555550101".into());
        for item in [
            &attachment_record,
            &attachment_row,
            &subject,
            &late,
            &sender,
        ] {
            insert(&conn, target, item, false);
        }
        conn.execute(
            "INSERT INTO message_attachments(message_id) VALUES(?1)",
            [attachment_row.record.message_id.to_string()],
        )
        .unwrap();
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        for item in [
            &attachment_record,
            &attachment_row,
            &subject,
            &late,
            &sender,
        ] {
            assert!(!is_suppressed(&conn, item.record.message_id).unwrap());
        }
    }

    #[test]
    fn unmerge_clears_suppression_and_seen_cascade_is_local() {
        let mut conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &mms, false);
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(is_suppressed(&conn, mms.record.message_id).unwrap());
        cascade_seen(&conn, rcs.record.message_id).unwrap();
        assert!(
            conn.query_row(
                "SELECT seen FROM messages WHERE id=?1",
                [mms.record.message_id.to_string()],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM seen_messages", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        conn.execute(
            "DELETE FROM conversation_merges WHERE source_id=?1",
            [source.to_string()],
        )
        .unwrap();
        assert!(!reconcile_dirty(&mut conn, 10).unwrap());
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
    }

    #[test]
    fn settled_reconciliation_is_read_only() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE duplicate_suppression_dirty(effective_conversation_id TEXT PRIMARY KEY NOT NULL);",
        )
        .unwrap();
        let before = conn.total_changes();
        assert!(!has_work(&conn).unwrap());
        assert!(!reconcile_dirty(&mut conn, 10).unwrap());
        assert_eq!(conn.total_changes(), before);
    }

    #[test]
    fn pending_media_state_prevents_false_suppression() {
        let conn = fixture();
        conn.execute_batch(
            "CREATE TABLE pending_rcs_media_states(message_id TEXT NOT NULL, attachment_index INTEGER NOT NULL);",
        )
        .unwrap();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &mms, false);
        conn.execute(
            "INSERT INTO pending_rcs_media_states(message_id, attachment_index) VALUES(?1, 0)",
            [rcs.record.message_id.to_string()],
        )
        .unwrap();
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
    }

    #[test]
    fn late_media_binding_invalidates_pair_and_requeues_conversation() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &mms, false);
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(is_suppressed(&conn, mms.record.message_id).unwrap());
        conn.execute_batch(
            "CREATE TABLE rcs_media_receive(message_id TEXT NOT NULL, attachment_index INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_media_receive(message_id, attachment_index) VALUES(?1, 0)",
            [rcs.record.message_id.to_string()],
        )
        .unwrap();
        invalidate_for_message(&conn, rcs.record.message_id).unwrap();
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
        assert!(has_work(&conn).unwrap());
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
    }

    #[test]
    fn clear_for_source_removes_only_pairs_of_departed_source() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        let other = ConversationId::new();
        merge(&conn, source, target);
        merge(&conn, other, target);
        let mut rcs_a = message(Transport::Rcs, target, 200_000);
        rcs_a.body = "a".into();
        let mut mms_a = message(Transport::Mms, source, 200_000);
        mms_a.body = "a".into();
        let mut rcs_b = message(Transport::Rcs, target, 200_000);
        rcs_b.body = "b".into();
        let mut mms_b = message(Transport::Mms, other, 200_000);
        mms_b.body = "b".into();
        for payload in [&rcs_a, &mms_a, &rcs_b, &mms_b] {
            insert(&conn, target, payload, false);
        }
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(is_suppressed(&conn, mms_a.record.message_id).unwrap());
        assert!(is_suppressed(&conn, mms_b.record.message_id).unwrap());
        clear_for_source(&conn, &source.to_string()).unwrap();
        assert!(!is_suppressed(&conn, mms_a.record.message_id).unwrap());
        assert!(is_suppressed(&conn, mms_b.record.message_id).unwrap());
    }

    #[test]
    fn may_have_twin_ignores_out_of_window_same_body() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let late = message(Transport::Mms, source, 200_000 + DUPLICATE_WINDOW_MS + 1);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &late, false);
        assert!(!may_have_twin(&conn, &rcs, &target.to_string()).unwrap());
        let in_window = message(Transport::Mms, source, 200_000 + DUPLICATE_WINDOW_MS);
        insert(&conn, target, &in_window, false);
        assert!(may_have_twin(&conn, &rcs, &target.to_string()).unwrap());
    }

    #[test]
    fn on_message_inserted_fast_exits_ineligible_messages_without_merge_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE messages(id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, effective_conversation_id TEXT NOT NULL, payload TEXT NOT NULL, actual_sent_at_ms INTEGER, seen INTEGER NOT NULL);
             CREATE TABLE message_attachments(message_id TEXT NOT NULL);
             CREATE TABLE send_cancellations(message_id TEXT NOT NULL, state TEXT NOT NULL);
             CREATE TABLE banner_candidates(kind TEXT NOT NULL, id TEXT NOT NULL);
             CREATE TABLE seen_messages(id TEXT PRIMARY KEY);
             CREATE TABLE contact_books(body TEXT NOT NULL, forgotten INTEGER NOT NULL);",
        )
        .unwrap();
        initialize(&conn).unwrap();
        let conversation = ConversationId::new();
        let sms = message(Transport::Sms, conversation, 200_000);
        let mut attachment = message(Transport::Rcs, conversation, 200_000);
        attachment.record.attachments.push(AttachmentReference {
            attachment_id: AttachmentId::new(),
            pending: false,
        });
        let mut empty_body = message(Transport::Rcs, conversation, 200_000);
        empty_body.body = String::new();
        let mut untimed = message(Transport::Mms, conversation, 200_000);
        untimed.sent_at_ms = None;
        let mut zero_time = message(Transport::Mms, conversation, 200_000);
        zero_time.sent_at_ms = Some(0);
        let mut subject = message(Transport::Mms, conversation, 200_000);
        subject.subject = Some("subject".into());
        for payload in [
            &sms,
            &attachment,
            &empty_body,
            &untimed,
            &zero_time,
            &subject,
        ] {
            on_message_inserted(&conn, payload).unwrap();
        }
    }

    #[test]
    fn on_message_inserted_suppresses_eligible_text_twin() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, false);
        insert(&conn, target, &mms, false);
        on_message_inserted(&conn, &mms).unwrap();
        assert!(is_suppressed(&conn, mms.record.message_id).unwrap());
    }

    #[test]
    fn reconcile_windowed_buckets_preserve_tie_break_on_repeated_text() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let r1 = message(Transport::Rcs, target, 200_000);
        let r2 = message(Transport::Rcs, target, 500_000);
        let m_far = message(Transport::Mms, source, 10_000);
        let m_mid = message(Transport::Mms, source, 150_000);
        let m_closest = message(Transport::Mms, source, 205_000);
        let m_late = message(Transport::Mms, source, 560_000);
        for payload in [&r1, &r2] {
            insert(&conn, target, payload, false);
        }
        for payload in [&m_far, &m_mid, &m_closest, &m_late] {
            insert(&conn, target, payload, false);
        }
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        let mut stmt = conn
            .prepare("SELECT message_id, canonical_message_id FROM suppressed_duplicate_messages ORDER BY message_id")
            .unwrap();
        let mut rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows.sort();
        let mut expected = vec![
            (
                m_closest.record.message_id.to_string(),
                r1.record.message_id.to_string(),
            ),
            (
                m_late.record.message_id.to_string(),
                r2.record.message_id.to_string(),
            ),
        ];
        expected.sort();
        assert_eq!(rows, expected);

        let canonical_of = |conn: &Connection, payload: &MessagePayload| -> String {
            conn.query_row(
                "SELECT canonical_message_id FROM suppressed_duplicate_messages WHERE message_id=?1",
                [payload.record.message_id.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };

        // Equal distance: the earlier RCS message wins the tie.
        let conn = fixture();
        merge(&conn, source, target);
        let mut early = message(Transport::Rcs, target, 490_000);
        early.body = "tie".into();
        let mut late = message(Transport::Rcs, target, 510_000);
        late.body = "tie".into();
        let mut mms = message(Transport::Mms, source, 500_000);
        mms.body = "tie".into();
        for payload in [&early, &late, &mms] {
            insert(&conn, target, payload, false);
        }
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert_eq!(
            canonical_of(&conn, &mms),
            early.record.message_id.to_string()
        );

        // Equal timestamps: the lower message ID wins the tie.
        let conn = fixture();
        merge(&conn, source, target);
        let mut first = message(Transport::Rcs, target, 800_000);
        first.body = "same".into();
        let mut second = message(Transport::Rcs, target, 800_000);
        second.body = "same".into();
        let mut twin = message(Transport::Mms, source, 800_000);
        twin.body = "same".into();
        for payload in [&first, &second, &twin] {
            insert(&conn, target, payload, false);
        }
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        let lower = [&first, &second]
            .into_iter()
            .min_by_key(|payload| payload.record.message_id.to_string())
            .unwrap();
        assert_eq!(
            canonical_of(&conn, &twin),
            lower.record.message_id.to_string()
        );
    }

    fn seen_of(conn: &Connection, id: &str) -> bool {
        conn.query_row("SELECT seen FROM messages WHERE id=?1", [id], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn deleting_canonical_message_restores_suppression_seen_unless_remotely_seen() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let twin = message(Transport::Mms, source, 200_000);
        let twin_id = twin.record.message_id.to_string();
        insert(&conn, target, &rcs, true);
        insert(&conn, target, &twin, false);
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        assert!(seen_of(&conn, &twin_id));
        conn.execute(
            "DELETE FROM messages WHERE id=?1",
            [rcs.record.message_id.to_string()],
        )
        .unwrap();
        assert!(!seen_of(&conn, &twin_id));
        assert!(!is_suppressed(&conn, twin.record.message_id).unwrap());

        // A twin the user marked seen remotely keeps its read state.
        let conn = fixture();
        merge(&conn, source, target);
        insert(&conn, target, &rcs, true);
        insert(&conn, target, &twin, false);
        conn.execute("INSERT INTO seen_messages(id) VALUES(?1)", [&twin_id])
            .unwrap();
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        conn.execute(
            "DELETE FROM messages WHERE id=?1",
            [rcs.record.message_id.to_string()],
        )
        .unwrap();
        assert!(seen_of(&conn, &twin_id));
        assert!(!is_suppressed(&conn, twin.record.message_id).unwrap());

        // A trigger from an older build is replaced, and a settled database initializes read-only.
        let conn = fixture();
        conn.execute_batch(
            "DROP TRIGGER suppressed_duplicate_messages_delete;
             CREATE TRIGGER suppressed_duplicate_messages_delete AFTER DELETE ON messages BEGIN DELETE FROM suppressed_duplicate_messages WHERE message_id = OLD.id OR canonical_message_id = OLD.id; END;",
        )
        .unwrap();
        initialize(&conn).unwrap();
        let trigger_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='suppressed_duplicate_messages_delete'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(trigger_sql.contains("seen_by_suppression"));
        conn.pragma_update(None, "query_only", true).unwrap();
        let before = conn.total_changes();
        initialize(&conn).unwrap();
        assert_eq!(conn.total_changes(), before);
    }

    #[test]
    fn may_have_twin_uses_effective_chronological_index() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("twin-index.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let mut statement = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", twin_in_window_sql()))
            .unwrap();
        let details = statement
            .query_map(
                params!["effective", "own", "rcs", "body", 1_i64, 2_i64],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            details.iter().any(|detail| {
                detail.contains("messages_effective_chronological")
                    && detail.contains("actual_sent_at_ms>?")
                    && detail.contains("actual_sent_at_ms<?")
            }),
            "plan was {details:?}"
        );
    }

    #[test]
    fn late_media_invalidation_restores_seen_and_preserves_banner() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, true);
        insert(&conn, target, &mms, false);
        conn.execute(
            "INSERT INTO banner_candidates(kind, id) VALUES('message', ?1)",
            [mms.record.message_id.to_string()],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TABLE rcs_media_receive(message_id TEXT NOT NULL, attachment_index INTEGER NOT NULL);",
        )
        .unwrap();
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        let mms_id = mms.record.message_id.to_string();
        assert!(is_suppressed(&conn, mms.record.message_id).unwrap());
        assert!(
            conn.query_row("SELECT seen FROM messages WHERE id=?1", [&mms_id], |r| r
                .get::<_, bool>(
                0
            ))
            .unwrap()
        );
        conn.execute(
            "INSERT INTO rcs_media_receive(message_id, attachment_index) VALUES(?1, 0)",
            [rcs.record.message_id.to_string()],
        )
        .unwrap();
        invalidate_for_message(&conn, rcs.record.message_id).unwrap();
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
        assert!(
            !conn
                .query_row("SELECT seen FROM messages WHERE id=?1", [&mms_id], |r| r
                    .get::<_, bool>(
                    0
                ))
                .unwrap()
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM banner_candidates WHERE kind='message' AND id=?1",
                [&mms_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn late_media_invalidation_keeps_seen_when_remotely_seen() {
        let conn = fixture();
        let target = ConversationId::new();
        let source = ConversationId::new();
        merge(&conn, source, target);
        let rcs = message(Transport::Rcs, target, 200_000);
        let mms = message(Transport::Mms, source, 200_000);
        insert(&conn, target, &rcs, true);
        insert(&conn, target, &mms, false);
        let mms_id = mms.record.message_id.to_string();
        conn.execute("INSERT INTO seen_messages(id) VALUES(?1)", [&mms_id])
            .unwrap();
        reconcile_conversation(&conn, &target.to_string()).unwrap();
        conn.execute_batch(
            "CREATE TABLE rcs_media_receive(message_id TEXT NOT NULL, attachment_index INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_media_receive(message_id, attachment_index) VALUES(?1, 0)",
            [rcs.record.message_id.to_string()],
        )
        .unwrap();
        invalidate_for_message(&conn, rcs.record.message_id).unwrap();
        assert!(!is_suppressed(&conn, mms.record.message_id).unwrap());
        assert!(
            conn.query_row("SELECT seen FROM messages WHERE id=?1", [&mms_id], |r| r
                .get::<_, bool>(
                0
            ))
            .unwrap()
        );
    }
}
