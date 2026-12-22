use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    ConversationId, Direction, Error, MessagePayload, Transport, conversation_match, parse,
};

const MERGE_MOVE_ROWS: i64 = 256;
const BACKFILL_ROWS: i64 = 64;
/// Upper bound on already-summarized rows a single backfill step may skip over.
const BACKFILL_SKIP_ROWS: i64 = 2_048;
/// Generation stamped on roster rows whose classification cannot change: SMS, RCS, `rcs_capture`,
/// and undecodable rows always classify as `(None, is_carrier)` regardless of `mms_own_addresses`
/// and `contact_books`, so `generation < current_generation` stays false and stale-roster passes
/// never re-decode them.
const GROUP_ROSTER_INVARIANT_GENERATION: i64 = i64::MAX;
const UNRESOLVED_RESUMMARIZE_ROWS: i64 = 64;
const CONVERSATION_UNRESOLVED_COUNTS_SEEDED_META: &str = "conversation_unresolved_counts_v1";
const CONVERSATION_UNMERGE_DIRTY_SEEDED_META: &str = "conversation_unmerge_dirty_v1";
const CONVERSATION_MERGE_RCS_ONE_TO_ONE_V1_META: &str = "conversation_merge_rcs_one_to_one_v1";
const MERGE_MEMBER_PAGE_SQL: &str = "SELECT local_order FROM messages INDEXED BY messages_conversation WHERE conversation_id=?1 AND local_order>?2 ORDER BY local_order LIMIT ?3";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MergeKind {
    OneToOne,
    GroupRcs,
    GroupCarrier,
}

impl MergeKind {
    fn code(self) -> &'static str {
        match self {
            Self::OneToOne => "one_to_one",
            Self::GroupRcs => "group_rcs",
            Self::GroupCarrier => "group_carrier",
        }
    }

    fn parse(value: &str) -> Result<Self, Error> {
        match value {
            "one_to_one" => Ok(Self::OneToOne),
            "group_rcs" => Ok(Self::GroupRcs),
            "group_carrier" => Ok(Self::GroupCarrier),
            _ => Err(Error::Database),
        }
    }
}

fn kind_from_table(conn: &Connection, table: &str, source_id: &str) -> Result<MergeKind, Error> {
    if !conversation_match::table_exists(conn, table)? {
        return Ok(MergeKind::OneToOne);
    }
    let kind: Option<String> = conn
        .query_row(
            &format!("SELECT kind FROM {table} WHERE source_id=?1"),
            [source_id],
            |row| row.get(0),
        )
        .optional()?;
    kind.as_deref()
        .map_or(Ok(MergeKind::OneToOne), MergeKind::parse)
}

fn edge_kind(conn: &Connection, source_id: &str) -> Result<MergeKind, Error> {
    kind_from_table(conn, "conversation_merge_kinds", source_id)
}

fn job_kind(conn: &Connection, source_id: &str) -> Result<MergeKind, Error> {
    kind_from_table(conn, "conversation_merge_job_kinds", source_id)
}

fn dirty_group_for(conv: &str, roster_key: Option<&str>) -> String {
    let roster = roster_key.map_or_else(String::new, |key| {
        format!(
            " OR cm.target_id IN (SELECT t.conversation_id FROM conversation_group_target_rosters t WHERE t.roster_key = {key})
               OR cm.target_id IN (SELECT r.conversation_id FROM conversation_group_rosters r WHERE r.roster_key = {key})"
        )
    });
    format!(
        "INSERT INTO conversation_unmerge_dirty(source_id)
         SELECT cm.source_id FROM conversation_merges cm
         WHERE cm.source_id = {conv} OR cm.target_id = {conv}{roster}
         ON CONFLICT(source_id) DO NOTHING;"
    )
}

/// Update-trigger guard for `conversation_group_rosters`: a bump of `message_count` alone (the
/// common case while a group grows) does not change any merge decision, so it must not dirty.
const GROUP_ROSTER_UPDATE_WHEN: &str = "OLD.conversation_id <> NEW.conversation_id OR OLD.roster_key IS NOT NEW.roster_key OR OLD.member_count <> NEW.member_count OR OLD.carrier_only <> NEW.carrier_only OR (OLD.message_count > 0) <> (NEW.message_count > 0) OR NEW.message_count < OLD.message_count";
const GROUP_ROSTER_UPDATE_TRIGGER: &str =
    "conversation_unmerge_dirty_group_conversation_group_rosters_update";

fn create_group_unmerge_dirty_triggers(
    conn: &Connection,
    table: &str,
    id_column: &str,
    key_template: Option<&str>,
    update_when: Option<&str>,
) -> Result<(), Error> {
    for (event, refs) in [
        ("insert", &["NEW"][..]),
        ("update", &["OLD", "NEW"][..]),
        ("delete", &["OLD"][..]),
    ] {
        let body: String = refs
            .iter()
            .map(|reference| {
                let key = key_template.map(|template| template.replace("{r}", reference));
                dirty_group_for(&format!("{reference}.{id_column}"), key.as_deref())
            })
            .collect();
        let when = match (event, update_when) {
            ("update", Some(clause)) => format!(" WHEN {clause}"),
            _ => String::new(),
        };
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_group_{table}_{event} AFTER {} ON {table}{when} BEGIN {body} END;",
            event.to_uppercase()
        ))?;
    }
    Ok(())
}

fn initialize_group_unmerge_dirty(conn: &Connection) -> Result<(), Error> {
    const ROSTER_KEY: &str = "{r}.roster_key";
    const ROSTER_OF_CONVERSATION: &str = "(SELECT roster_key FROM conversation_group_target_rosters WHERE conversation_group_target_rosters.conversation_id = {r}.conversation_id)";
    // An unguarded update trigger from an earlier build must be replaced, not kept by IF NOT EXISTS.
    let unguarded_roster_trigger: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
           WHERE type='trigger' AND name=?1
             AND instr(COALESCE(sql,''),'OLD.roster_key IS NOT NEW.roster_key')=0)",
        [GROUP_ROSTER_UPDATE_TRIGGER],
        |row| row.get(0),
    )?;
    if unguarded_roster_trigger {
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS conversation_unmerge_dirty_group_conversation_group_rosters_update;",
        )?;
    }
    create_group_unmerge_dirty_triggers(
        conn,
        "conversation_group_rosters",
        "conversation_id",
        Some(ROSTER_KEY),
        Some(GROUP_ROSTER_UPDATE_WHEN),
    )?;
    create_group_unmerge_dirty_triggers(
        conn,
        "conversation_group_target_rosters",
        "conversation_id",
        Some(ROSTER_KEY),
        None,
    )?;
    create_group_unmerge_dirty_triggers(conn, "conversation_merge_kinds", "source_id", None, None)?;
    if conversation_match::table_exists(conn, "rcs_group_create_ledger")? {
        create_group_unmerge_dirty_triggers(
            conn,
            "rcs_group_create_ledger",
            "conversation_id",
            None,
            None,
        )?;
    }
    for table in ["rcs_group_mapping", "conversation_group_meta"] {
        if conversation_match::table_exists(conn, table)? {
            create_group_unmerge_dirty_triggers(
                conn,
                table,
                "conversation_id",
                Some(ROSTER_OF_CONVERSATION),
                None,
            )?;
        }
    }
    Ok(())
}

fn encode_roster_key(members: &BTreeSet<String>) -> String {
    members
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn sync_group_target_roster(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<(), Error> {
    sync_group_target_roster_id(conn, &conversation_id.to_string(), true)
}

fn sync_group_target_roster_id(
    conn: &Connection,
    conversation_id: &str,
    mark_dirty: bool,
) -> Result<(), Error> {
    let members = conn
        .prepare(
            "SELECT canonical_address FROM conversation_group_members WHERE conversation_id = ?1 ORDER BY canonical_address",
        )?
        .query_map([conversation_id], |row| row.get::<_, String>(0))?
        .collect::<Result<BTreeSet<_>, _>>()?;
    if members.len() >= 2 && members.iter().all(|address| valid_e164(address)) {
        conn.execute(
            "INSERT INTO conversation_group_target_rosters(conversation_id, roster_key, member_count) VALUES(?1, ?2, ?3) ON CONFLICT(conversation_id) DO UPDATE SET roster_key=excluded.roster_key, member_count=excluded.member_count",
            params![
                conversation_id,
                encode_roster_key(&members),
                members.len() as i64
            ],
        )?;
    } else {
        conn.execute(
            "DELETE FROM conversation_group_target_rosters WHERE conversation_id = ?1",
            [conversation_id],
        )?;
    }
    if conversation_match::table_exists(conn, "conversation_group_target_roster_dirty")? {
        conn.execute(
            "DELETE FROM conversation_group_target_roster_dirty WHERE conversation_id = ?1",
            [conversation_id],
        )?;
    }
    if mark_dirty {
        crate::set_meta(conn, "conversation_merge_dirty", "1")?;
    }
    Ok(())
}

fn initialize_group_merges(conn: &Connection) -> Result<(), Error> {
    let outdated_gen_index: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='conversation_group_message_rosters_gen'
           AND instr(COALESCE(sql,''),'generation, conversation_id, message_id')=0
           AND instr(COALESCE(sql,''),'generation,conversation_id,message_id')=0)",
        [],
        |row| row.get(0),
    )?;
    if outdated_gen_index {
        conn.execute_batch("DROP INDEX IF EXISTS conversation_group_message_rosters_gen;")?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_group_message_rosters(
           message_id TEXT PRIMARY KEY,
           conversation_id TEXT NOT NULL,
           roster_key TEXT,
           is_carrier INTEGER NOT NULL,
           generation INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS conversation_group_message_rosters_conv ON conversation_group_message_rosters(conversation_id, roster_key);
         CREATE INDEX IF NOT EXISTS conversation_group_message_rosters_gen ON conversation_group_message_rosters(generation, conversation_id, message_id);
         CREATE INDEX IF NOT EXISTS conversation_group_message_rosters_conv_gen ON conversation_group_message_rosters(conversation_id, generation);
         CREATE TABLE IF NOT EXISTS conversation_group_rosters(
           conversation_id TEXT PRIMARY KEY,
           roster_key TEXT,
           member_count INTEGER NOT NULL,
           carrier_only INTEGER NOT NULL,
           message_count INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS conversation_group_rosters_key ON conversation_group_rosters(roster_key) WHERE roster_key IS NOT NULL;
         CREATE TABLE IF NOT EXISTS conversation_group_target_rosters(
           conversation_id TEXT PRIMARY KEY,
           roster_key TEXT NOT NULL,
           member_count INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS conversation_group_target_rosters_key ON conversation_group_target_rosters(roster_key);
         CREATE TABLE IF NOT EXISTS conversation_group_target_roster_dirty(conversation_id TEXT PRIMARY KEY NOT NULL);
         CREATE TABLE IF NOT EXISTS conversation_merge_kinds(
           source_id TEXT PRIMARY KEY,
           kind TEXT NOT NULL CHECK(kind IN ('one_to_one','group_rcs','group_carrier'))
         );
         CREATE TABLE IF NOT EXISTS conversation_merge_job_kinds(
           source_id TEXT PRIMARY KEY,
           kind TEXT NOT NULL CHECK(kind IN ('one_to_one','group_rcs','group_carrier'))
         );
         CREATE TABLE IF NOT EXISTS conversation_merge_moved_threads(
           source_id TEXT NOT NULL,
           source_device_id TEXT NOT NULL,
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           provider_thread_id TEXT NOT NULL,
           PRIMARY KEY(source_id, source_device_id, source_generation, subscription_id, provider_thread_id)
         );
         CREATE INDEX IF NOT EXISTS conversation_merge_moved_threads_thread ON conversation_merge_moved_threads(source_device_id, source_generation, subscription_id, provider_thread_id);",
    )?;
    // Triggers on `messages` must never reference merge tables: pre-v64 schemas drop them.
    if conversation_match::table_exists(conn, "messages")? {
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS conversation_group_message_rosters_delete AFTER DELETE ON messages BEGIN
               DELETE FROM conversation_group_message_rosters WHERE message_id = OLD.id;
               DELETE FROM conversation_group_rosters WHERE conversation_id = OLD.conversation_id;
               INSERT INTO metadata(k,v) VALUES('conversation_merge_dirty','1') ON CONFLICT(k) DO UPDATE SET v='1';
             END;",
        )?;
    }
    let bump_generation = "INSERT INTO metadata(k,v) VALUES('conversation_group_roster_generation','1') ON CONFLICT(k) DO UPDATE SET v=CAST(v AS INTEGER)+1;
         INSERT INTO metadata(k,v) VALUES('conversation_merge_dirty','1') ON CONFLICT(k) DO UPDATE SET v='1';";
    if conversation_match::table_exists(conn, "mms_own_addresses")? {
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS conversation_group_roster_mms_own_addresses_insert AFTER INSERT ON mms_own_addresses BEGIN {bump_generation} END;
             CREATE TRIGGER IF NOT EXISTS conversation_group_roster_mms_own_addresses_update AFTER UPDATE OF address ON mms_own_addresses WHEN OLD.address<>NEW.address BEGIN {bump_generation} END;
             CREATE TRIGGER IF NOT EXISTS conversation_group_roster_mms_own_addresses_delete AFTER DELETE ON mms_own_addresses BEGIN {bump_generation} END;"
        ))?;
    }
    if conversation_match::table_exists(conn, "contact_books")? {
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS conversation_group_roster_contact_books_insert AFTER INSERT ON contact_books BEGIN {bump_generation} END;
             CREATE TRIGGER IF NOT EXISTS conversation_group_roster_contact_books_update AFTER UPDATE OF body, forgotten ON contact_books WHEN OLD.body<>NEW.body OR OLD.forgotten<>NEW.forgotten BEGIN {bump_generation} END;
             CREATE TRIGGER IF NOT EXISTS conversation_group_roster_contact_books_delete AFTER DELETE ON contact_books BEGIN {bump_generation} END;"
        ))?;
    }
    if conversation_match::table_exists(conn, "conversation_group_members")? {
        let mark = |id: &str| {
            format!(
                "INSERT INTO conversation_group_target_roster_dirty(conversation_id) VALUES({id}) ON CONFLICT(conversation_id) DO NOTHING;
                 INSERT INTO metadata(k,v) VALUES('conversation_merge_dirty','1') ON CONFLICT(k) DO UPDATE SET v='1';"
            )
        };
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS conversation_group_target_roster_members_insert AFTER INSERT ON conversation_group_members BEGIN {} END;
             CREATE TRIGGER IF NOT EXISTS conversation_group_target_roster_members_update AFTER UPDATE ON conversation_group_members BEGIN {}{} END;
             CREATE TRIGGER IF NOT EXISTS conversation_group_target_roster_members_delete AFTER DELETE ON conversation_group_members BEGIN {} END;",
            mark("NEW.conversation_id"),
            mark("OLD.conversation_id"),
            mark("NEW.conversation_id"),
            mark("OLD.conversation_id"),
        ))?;
    }
    if crate::get_meta(conn, "conversation_group_rosters_v1")?.as_deref() != Some("1") {
        if conversation_match::table_exists(conn, "conversation_group_members")? {
            let conversation_ids = conn
                .prepare("SELECT DISTINCT conversation_id FROM conversation_group_members")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for conversation_id in conversation_ids {
                sync_group_target_roster_id(conn, &conversation_id, false)?;
            }
        }
        let has_messages = conversation_match::table_exists(conn, "messages")?
            && conn.query_row("SELECT EXISTS(SELECT 1 FROM messages)", [], |row| {
                row.get::<_, bool>(0)
            })?;
        if has_messages {
            crate::set_meta(conn, "conversation_group_roster_cursor", "0")?;
            crate::set_meta(conn, "conversation_group_roster_backfill_done", "0")?;
            crate::set_meta(conn, "conversation_merge_dirty", "1")?;
        } else {
            // Fresh or empty databases stay idle: no backfill and no dirty flag.
            crate::set_meta(conn, "conversation_group_roster_backfill_done", "1")?;
        }
        crate::set_meta(conn, "conversation_group_rosters_v1", "1")?;
    }
    if conversation_match::table_exists(conn, "conversation_unmerge_dirty")?
        && conversation_match::table_exists(conn, "conversation_merges")?
    {
        initialize_group_unmerge_dirty(conn)?;
    }
    Ok(())
}

pub(crate) fn initialize_unresolved_counts(conn: &Connection) -> Result<(), Error> {
    initialize_unmerge_dirty(conn)?;
    if !conversation_match::table_exists(conn, "conversation_counterpart_messages")? {
        return Ok(());
    }
    initialize_group_merges(conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_unresolved_counts(
           conversation_id TEXT NOT NULL,
           generation INTEGER NOT NULL,
           unresolved_count INTEGER NOT NULL,
           PRIMARY KEY(conversation_id, generation)
         );
         CREATE TRIGGER IF NOT EXISTS conversation_unresolved_counts_insert
         AFTER INSERT ON conversation_counterpart_messages WHEN NEW.unresolved<>0 BEGIN
           INSERT INTO conversation_unresolved_counts(conversation_id, generation, unresolved_count)
           SELECT cid, NEW.generation, 1
           FROM (
             SELECT COALESCE(NULLIF(NEW.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = NEW.message_id)) AS cid
           )
           WHERE cid IS NOT NULL AND cid <> ''
           ON CONFLICT(conversation_id, generation) DO UPDATE SET unresolved_count = unresolved_count + 1;
         END;
         CREATE TRIGGER IF NOT EXISTS conversation_unresolved_counts_delete
         AFTER DELETE ON conversation_counterpart_messages WHEN OLD.unresolved<>0 BEGIN
           UPDATE conversation_unresolved_counts
           SET unresolved_count = unresolved_count - 1
           WHERE conversation_id = COALESCE(NULLIF(OLD.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = OLD.message_id))
             AND generation = OLD.generation;
           DELETE FROM conversation_unresolved_counts
           WHERE conversation_id = COALESCE(NULLIF(OLD.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = OLD.message_id))
             AND generation = OLD.generation
             AND unresolved_count <= 0;
         END;
         CREATE TRIGGER IF NOT EXISTS conversation_unresolved_counts_update
         AFTER UPDATE ON conversation_counterpart_messages
         WHEN OLD.unresolved <> NEW.unresolved
           OR OLD.generation <> NEW.generation
           OR (OLD.conversation_id <> '' AND NEW.conversation_id <> OLD.conversation_id)
         BEGIN
           UPDATE conversation_unresolved_counts
           SET unresolved_count = unresolved_count - 1
           WHERE OLD.unresolved <> 0
             AND conversation_id = COALESCE(NULLIF(OLD.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = OLD.message_id))
             AND generation = OLD.generation;
           DELETE FROM conversation_unresolved_counts
           WHERE OLD.unresolved <> 0
             AND conversation_id = COALESCE(NULLIF(OLD.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = OLD.message_id))
             AND generation = OLD.generation
             AND unresolved_count <= 0;
           INSERT INTO conversation_unresolved_counts(conversation_id, generation, unresolved_count)
           SELECT cid, NEW.generation, 1
           FROM (
             SELECT COALESCE(NULLIF(NEW.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = NEW.message_id)) AS cid
           )
           WHERE NEW.unresolved <> 0 AND cid IS NOT NULL AND cid <> ''
           ON CONFLICT(conversation_id, generation) DO UPDATE SET unresolved_count = unresolved_count + 1;
         END;",
    )?;
    if crate::get_meta(conn, CONVERSATION_UNRESOLVED_COUNTS_SEEDED_META)?.as_deref() != Some("1") {
        conn.execute_batch(
            "UPDATE conversation_counterpart_messages
             SET conversation_id = COALESCE((SELECT m.conversation_id FROM messages m WHERE m.id = conversation_counterpart_messages.message_id), '')
             WHERE conversation_id = '';
             DELETE FROM conversation_unresolved_counts;
             INSERT INTO conversation_unresolved_counts(conversation_id, generation, unresolved_count)
             SELECT COALESCE(NULLIF(u.conversation_id, ''), m.conversation_id) AS cid, u.generation, COUNT(*)
             FROM conversation_counterpart_messages u
             LEFT JOIN messages m ON m.id = u.message_id
             WHERE u.unresolved <> 0
               AND COALESCE(NULLIF(u.conversation_id, ''), m.conversation_id) IS NOT NULL
               AND COALESCE(NULLIF(u.conversation_id, ''), m.conversation_id) <> ''
             GROUP BY cid, u.generation;",
        )?;
        crate::set_meta(conn, CONVERSATION_UNRESOLVED_COUNTS_SEEDED_META, "1")?;
    }
    if crate::get_meta(conn, CONVERSATION_MERGE_RCS_ONE_TO_ONE_V1_META)?.as_deref() != Some("1") {
        if conversation_match::table_exists(conn, "conversation_counterparts")?
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_counterparts)",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            crate::set_meta(conn, "conversation_merge_dirty", "1")?;
        }
        crate::set_meta(conn, CONVERSATION_MERGE_RCS_ONE_TO_ONE_V1_META, "1")?;
    }
    Ok(())
}

fn dirty_unmerge_for(id: &str) -> String {
    format!(
        "INSERT INTO conversation_unmerge_dirty(source_id)
         SELECT cm.source_id FROM conversation_merges cm
         WHERE cm.source_id = {id} OR cm.target_id = {id}
            OR cm.target_id IN (
                SELECT cc.conversation_id FROM conversation_counterparts cc
                WHERE cc.canonical_address IS NOT NULL
                  AND cc.canonical_address = (SELECT xcc.canonical_address FROM conversation_counterparts xcc WHERE xcc.conversation_id = {id})
            )
         ON CONFLICT(source_id) DO NOTHING;"
    )
}

fn dirty_unmerge_for_address(address: &str) -> String {
    format!(
        "INSERT INTO conversation_unmerge_dirty(source_id)
         SELECT cm.source_id FROM conversation_merges cm
         JOIN conversation_counterparts cc ON cc.conversation_id = cm.target_id
         WHERE {address} IS NOT NULL AND cc.canonical_address = {address}
         ON CONFLICT(source_id) DO NOTHING;"
    )
}

fn initialize_unmerge_dirty(conn: &Connection) -> Result<(), Error> {
    if !conversation_match::table_exists(conn, "conversation_merges")?
        || !conversation_match::table_exists(conn, "conversation_counterparts")?
    {
        return Ok(());
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_unmerge_dirty(source_id TEXT PRIMARY KEY NOT NULL);",
    )?;
    for (event, refs) in [
        ("INSERT", &["NEW.source_id", "NEW.target_id"][..]),
        (
            "UPDATE",
            &[
                "OLD.source_id",
                "OLD.target_id",
                "NEW.source_id",
                "NEW.target_id",
            ][..],
        ),
        ("DELETE", &["OLD.source_id", "OLD.target_id"][..]),
    ] {
        let prefix = match event {
            "INSERT" => {
                "INSERT INTO conversation_unmerge_dirty(source_id) VALUES(NEW.source_id) ON CONFLICT(source_id) DO NOTHING;"
            }
            "UPDATE" => {
                "DELETE FROM conversation_unmerge_dirty WHERE source_id=OLD.source_id AND OLD.source_id<>NEW.source_id; INSERT INTO conversation_unmerge_dirty(source_id) VALUES(NEW.source_id) ON CONFLICT(source_id) DO NOTHING;"
            }
            _ => "DELETE FROM conversation_unmerge_dirty WHERE source_id=OLD.source_id;",
        };
        let body = refs
            .iter()
            .map(|id| dirty_unmerge_for(id))
            .collect::<String>();
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_merges_{} AFTER {event} ON conversation_merges BEGIN {prefix} {body} END;",
            event.to_lowercase()
        ))?;
    }
    for (event, ids, addresses) in [
        (
            "INSERT",
            &["NEW.conversation_id"][..],
            &["NEW.canonical_address"][..],
        ),
        (
            "UPDATE",
            &["OLD.conversation_id", "NEW.conversation_id"][..],
            &["OLD.canonical_address", "NEW.canonical_address"][..],
        ),
        (
            "DELETE",
            &["OLD.conversation_id"][..],
            &["OLD.canonical_address"][..],
        ),
    ] {
        let body = ids
            .iter()
            .map(|id| dirty_unmerge_for(id))
            .chain(addresses.iter().map(|addr| dirty_unmerge_for_address(addr)))
            .collect::<String>();
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_counterparts_{} AFTER {event} ON conversation_counterparts BEGIN {body} END;",
            event.to_lowercase()
        ))?;
    }
    for (table, column) in [
        ("rcs_mirror_ids", "conversation_id"),
        ("rcs_group_mapping", "conversation_id"),
        ("conversation_group_members", "conversation_id"),
        ("conversation_group_meta", "conversation_id"),
        ("rcs_link_eligibility_projection", "conversation_id"),
        ("rcs_conversation_metadata", "conversation_id"),
        ("rcs_lane_ownership", "conversation_id"),
        ("rcs_conversation_mappings", "peppy_conversation_id"),
    ] {
        if !conversation_match::table_exists(conn, table)? {
            continue;
        }
        for (event, refs) in [
            ("INSERT", &["NEW"][..]),
            ("UPDATE", &["OLD", "NEW"][..]),
            ("DELETE", &["OLD"][..]),
        ] {
            let body = refs
                .iter()
                .map(|r| dirty_unmerge_for(&format!("{r}.{column}")))
                .collect::<String>();
            conn.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_{table}_{} AFTER {event} ON {table} BEGIN {body} END;",
                event.to_lowercase()
            ))?;
        }
    }
    if conversation_match::table_exists(conn, "conversation_counterpart_messages")? {
        for (event, refs, condition) in [
            ("INSERT", &["NEW"][..], "NEW.unresolved <> 0"),
            (
                "UPDATE",
                &["OLD", "NEW"][..],
                "OLD.unresolved <> NEW.unresolved OR OLD.conversation_id <> NEW.conversation_id",
            ),
            ("DELETE", &["OLD"][..], "OLD.unresolved <> 0"),
        ] {
            let body = refs.iter().map(|r| dirty_unmerge_for(&format!("COALESCE(NULLIF({r}.conversation_id, ''), (SELECT conversation_id FROM messages WHERE id = {r}.message_id))"))).collect::<String>();
            conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_messages_{} AFTER {event} ON conversation_counterpart_messages WHEN {condition} BEGIN {body} END;", event.to_lowercase()))?;
        }
        if conversation_match::table_exists(conn, "messages")? {
            conn.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_message_insert AFTER INSERT ON messages
                 WHEN EXISTS(SELECT 1 FROM conversation_counterpart_messages u WHERE u.message_id=NEW.id AND u.unresolved<>0)
                 BEGIN {} END;", dirty_unmerge_for("NEW.conversation_id")
            ))?;
        }
    }
    if conversation_match::table_exists(conn, "metadata")? {
        for (event, refs, condition) in [
            (
                "INSERT",
                &["NEW"][..],
                "NEW.k LIKE 'conversation_rcs_reported:%'",
            ),
            (
                "UPDATE",
                &["OLD", "NEW"][..],
                "OLD.k LIKE 'conversation_rcs_reported:%' OR NEW.k LIKE 'conversation_rcs_reported:%'",
            ),
            (
                "DELETE",
                &["OLD"][..],
                "OLD.k LIKE 'conversation_rcs_reported:%'",
            ),
        ] {
            let body = refs
                .iter()
                .map(|r| dirty_unmerge_for(&format!("substr({r}.k, 27)")))
                .collect::<String>();
            conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_reported_{} AFTER {event} ON metadata WHEN {condition} BEGIN {body} END;", event.to_lowercase()))?;
        }
        for event in ["INSERT", "UPDATE"] {
            conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS conversation_unmerge_dirty_repair_done_{} AFTER {event} ON metadata WHEN NEW.k='conversation_merge_rcs_repair_v1' AND NEW.v='1' BEGIN INSERT INTO conversation_unmerge_dirty(source_id) SELECT source_id FROM conversation_merges WHERE true ON CONFLICT(source_id) DO NOTHING; END;", event.to_lowercase()))?;
        }
        if crate::get_meta(conn, CONVERSATION_UNMERGE_DIRTY_SEEDED_META)?.as_deref() != Some("1") {
            conn.execute_batch("INSERT OR IGNORE INTO conversation_unmerge_dirty(source_id) SELECT source_id FROM conversation_merges;")?;
            crate::set_meta(conn, CONVERSATION_UNMERGE_DIRTY_SEEDED_META, "1")?;
        }
    }
    Ok(())
}

fn excluded_group_sql(id_expr: &str) -> String {
    format!(
        "(
        EXISTS(SELECT 1 FROM rcs_group_mapping g WHERE g.conversation_id={id_expr})
        OR (SELECT COUNT(*) FROM conversation_group_members g WHERE g.conversation_id={id_expr})>=2
        OR EXISTS(SELECT 1 FROM conversation_group_meta g WHERE g.conversation_id={id_expr})
    )"
    )
}

fn synced_rcs_one_to_one_sql(id_expr: &str) -> String {
    format!("(
        EXISTS(SELECT 1 FROM conversation_counterparts cc WHERE cc.conversation_id={id_expr} AND cc.carrier_only=0)
        OR EXISTS(SELECT 1 FROM rcs_link_eligibility_projection e WHERE e.conversation_id={id_expr} AND e.eligibility='eligible')
        OR EXISTS(SELECT 1 FROM rcs_conversation_metadata m WHERE m.conversation_id={id_expr})
        OR EXISTS(SELECT 1 FROM metadata k WHERE k.k=('conversation_rcs_reported:'||{id_expr}))
    )")
}

fn local_rcs_hold_sql(id_expr: &str) -> String {
    format!("(
        EXISTS(SELECT 1 FROM rcs_conversation_mappings r WHERE r.peppy_conversation_id={id_expr} AND r.invalidated_at_ms IS NULL)
        OR EXISTS(SELECT 1 FROM rcs_lane_ownership o WHERE o.conversation_id={id_expr})
        OR EXISTS(SELECT 1 FROM rcs_mirror_ids r WHERE r.conversation_id={id_expr} AND r.source='link')
    )")
}

fn excluded_carrier_source_for_rcs_target_sql(id_expr: &str) -> String {
    format!(
        "({} OR {} OR {})",
        excluded_group_sql(id_expr),
        synced_rcs_one_to_one_sql(id_expr),
        local_rcs_hold_sql(id_expr)
    )
}

pub(crate) fn excluded_rcs_or_group_sql(id_expr: &str) -> String {
    format!(
        "(EXISTS(SELECT 1 FROM rcs_mirror_ids r WHERE r.conversation_id={id_expr} AND r.source='capture') OR {})",
        excluded_carrier_source_for_rcs_target_sql(id_expr)
    )
}

pub(crate) fn mark_rcs_reported(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<(), Error> {
    conn.execute(
        "INSERT OR IGNORE INTO metadata(k,v) VALUES(?,'1')",
        [format!("conversation_rcs_reported:{conversation_id}")],
    )?;
    crate::set_meta(conn, "conversation_merge_dirty", "1")
}

pub(crate) fn mark_rcs_reported_for_message(
    conn: &Connection,
    message_id: crate::MessageId,
) -> Result<(), Error> {
    let id: Option<String> = conn
        .query_row(
            "SELECT conversation_id FROM messages WHERE id=?",
            [message_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        mark_rcs_reported(conn, parse(&id)?)?;
    }
    Ok(())
}

/// Records each message once, whether reached by insertion or the historical scan.
pub(crate) fn summarize(conn: &Connection, message: &MessagePayload) -> Result<(), Error> {
    let region = conversation_match::identity_region(conn)?;
    let addresses = match message.direction {
        Direction::Incoming => message.sender_address.iter().cloned().collect(),
        Direction::Outgoing => message.recipients.clone(),
    };
    let participants = if message.transport == Transport::Mms {
        conversation_match::message_recipient_set(
            conn,
            message,
            Some(&region),
            &mut conversation_match::OwnAddressCache::new(),
        )?
    } else {
        Some(conversation_match::recipient_set(&addresses, Some(&region)))
    };
    let generation = crate::get_meta(conn, "conversation_mms_generation")?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if conn.execute(
        "INSERT OR IGNORE INTO conversation_counterpart_messages(message_id,unresolved,generation,conversation_id) VALUES(?,?,?,?)",
        params![message.record.message_id.to_string(), participants.is_none(), generation, message.record.conversation_id.to_string()],
    )? == 0 {
        return Ok(());
    }
    if conversation_match::table_exists(conn, "conversation_group_message_rosters")? {
        let message_id = message.record.message_id.to_string();
        let conversation_id = message.record.conversation_id.to_string();
        // Both return paths below mark the merge pass dirty, so roster writes skip their own mark.
        if is_carrier_mms(message) {
            let all_own = vault_own_addresses(conn, &region)?;
            let generation = group_roster_generation(conn)?;
            let (roster_key, is_carrier) = group_roster_for_message(
                conn,
                message,
                &region,
                &mut conversation_match::OwnAddressCache::new(),
                &all_own,
            )?;
            record_group_message_roster(
                conn,
                &message_id,
                &conversation_id,
                roster_key.as_deref(),
                is_carrier,
                generation,
            )?;
        } else {
            let is_carrier = message.transport != Transport::Rcs && !message.rcs_capture;
            record_group_message_roster(
                conn,
                &message_id,
                &conversation_id,
                None,
                is_carrier,
                GROUP_ROSTER_INVARIANT_GENERATION,
            )?;
        }
    }
    let Some(participants) = participants else {
        crate::set_meta(conn, "conversation_merge_dirty", "1")?;
        return Ok(());
    };
    let participants_none = if message.transport == Transport::Mms {
        conversation_match::message_recipient_set(
            conn,
            message,
            None,
            &mut conversation_match::OwnAddressCache::new(),
        )?
    } else {
        Some(conversation_match::recipient_set(&addresses, None))
    };
    let msg_provenance = if participants_none.as_ref() == Some(&participants)
        && participants.iter().all(|addr| {
            addr.starts_with('+') && phonenumber::parse(None, addr).is_ok_and(|n| n.is_valid())
        }) {
        "*"
    } else {
        region.as_str()
    };
    let pre_existing: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_counterparts WHERE conversation_id=?)",
        [message.record.conversation_id.to_string()],
        |r| r.get(0),
    )?;
    let prov_key = format!(
        "conversation_counterpart_region:{}",
        message.record.conversation_id
    );
    let current_prov = crate::get_meta(conn, &prov_key)?;
    let next_prov = if !pre_existing {
        msg_provenance
    } else {
        match current_prov.as_deref() {
            Some("*") => msg_provenance,
            Some(existing)
                if !existing.is_empty()
                    && (msg_provenance == "*" || existing == msg_provenance) =>
            {
                existing
            }
            _ => "",
        }
    };
    crate::set_meta(conn, &prov_key, next_prov)?;
    let count = participants.len();
    let address = participants.first();
    conn.execute(
        "INSERT INTO conversation_counterparts(conversation_id,canonical_address,counterparts,carrier_only,has_group,message_count)
         VALUES(?,?,?,?,?,1)
         ON CONFLICT(conversation_id) DO UPDATE SET
           counterparts=CASE WHEN counterparts=1 AND excluded.counterparts=1 AND canonical_address=excluded.canonical_address THEN 1 ELSE 2 END,
           carrier_only=carrier_only AND excluded.carrier_only,
           has_group=has_group OR excluded.has_group,
           message_count=message_count+1",
        params![message.record.conversation_id.to_string(), address, count as i64,
            message.transport != Transport::Rcs, count != 1],
    )?;
    crate::set_meta(conn, "conversation_merge_dirty", "1")?;
    Ok(())
}

type CounterpartSummary = (Option<String>, i64, bool, bool, i64);

fn counterpart_summary(
    conn: &Connection,
    id: ConversationId,
) -> Result<Option<CounterpartSummary>, Error> {
    Ok(conn
        .query_row(
            "SELECT canonical_address,counterparts,carrier_only,has_group,message_count FROM conversation_counterparts WHERE conversation_id=?",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?)
}

fn valid_e164(address: &str) -> bool {
    address.starts_with('+')
        && phonenumber::parse(None, address).is_ok_and(|number| number.is_valid())
}

fn eligible_carrier_with_exclusion(
    conn: &Connection,
    id: ConversationId,
    exclude_capture_mirror: bool,
) -> Result<bool, Error> {
    let summary = counterpart_summary(conn, id)?;
    let Some((Some(address), 1, true, false, count)) = summary else {
        return Ok(false);
    };
    if count == 0 || !valid_e164(&address) {
        return Ok(false);
    }
    let exclusion = if exclude_capture_mirror {
        excluded_rcs_or_group_sql
    } else {
        excluded_carrier_source_for_rcs_target_sql
    };
    let excluded: bool = conn.query_row(
        &format!("SELECT {}
          OR EXISTS(SELECT 1 FROM conversation_counterpart_messages WHERE conversation_id=?1 AND unresolved=1)
          OR EXISTS(
            SELECT 1 FROM conversation_merges m JOIN conversation_counterparts child ON child.conversation_id=m.source_id
            JOIN conversation_counterparts parent ON parent.conversation_id=m.target_id
            WHERE m.target_id=?1 AND (child.counterparts<>1 OR child.carrier_only<>1 OR child.has_group<>0
              OR child.canonical_address IS NOT parent.canonical_address
              OR EXISTS(SELECT 1 FROM conversation_counterpart_messages u WHERE u.conversation_id=child.conversation_id AND u.unresolved=1)
              OR {})
          )", exclusion("?1"), exclusion("child.conversation_id")),
        [id.to_string()],
        |row| row.get(0),
    )?;
    Ok(!excluded)
}

fn eligible(conn: &Connection, id: ConversationId) -> Result<bool, Error> {
    eligible_carrier_with_exclusion(conn, id, true)
}

fn eligible_carrier_for_rcs_target(conn: &Connection, id: ConversationId) -> Result<bool, Error> {
    eligible_carrier_with_exclusion(conn, id, false)
}

fn canonical_address_of(conn: &Connection, id: ConversationId) -> Result<Option<String>, Error> {
    Ok(counterpart_summary(conn, id)?.and_then(|summary| summary.0))
}

fn repair_is_complete(conn: &Connection) -> Result<bool, Error> {
    Ok(crate::get_meta(conn, "conversation_merge_rcs_repair_v1")?.as_deref() == Some("1"))
}

fn rcs_target_self_eligible(
    conn: &Connection,
    id: ConversationId,
) -> Result<Option<String>, Error> {
    let Some((Some(address), 1, _, false, count)) = counterpart_summary(conn, id)? else {
        return Ok(None);
    };
    if count <= 0 || !valid_e164(&address) {
        return Ok(None);
    }
    let eligible: bool = conn.query_row(
        &format!("SELECT {} AND NOT {} AND NOT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?1)
          AND NOT EXISTS(SELECT 1 FROM conversation_counterpart_messages WHERE conversation_id=?1 AND unresolved=1)",
            synced_rcs_one_to_one_sql("?1"), excluded_group_sql("?1")),
        [id.to_string()], |row| row.get(0),
    )?;
    Ok(eligible.then_some(address))
}

fn eligible_rcs_target(conn: &Connection, id: ConversationId) -> Result<bool, Error> {
    if rcs_target_self_eligible(conn, id)?.is_none() {
        return Ok(false);
    }
    let bad_child: bool = conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM conversation_merges m
          JOIN conversation_counterparts child ON child.conversation_id=m.source_id
          JOIN conversation_counterparts parent ON parent.conversation_id=m.target_id
          WHERE m.target_id=?1 AND (child.counterparts<>1 OR child.carrier_only<>1 OR child.has_group<>0
          OR child.canonical_address IS NOT parent.canonical_address
          OR EXISTS(SELECT 1 FROM conversation_counterpart_messages u WHERE u.conversation_id=child.conversation_id AND u.unresolved=1)
          OR {}))", excluded_carrier_source_for_rcs_target_sql("child.conversation_id")),
        [id.to_string()], |row| row.get(0),
    )?;
    Ok(!bad_child)
}

fn unique_rcs_target_for_address(
    conn: &Connection,
    address: &str,
) -> Result<Option<ConversationId>, Error> {
    if !repair_is_complete(conn)? || !valid_e164(address) {
        return Ok(None);
    }
    let synced = synced_rcs_one_to_one_sql("c.conversation_id");
    let group = excluded_group_sql("c.conversation_id");
    let local = local_rcs_hold_sql("c.conversation_id");
    let rows: Vec<(String, bool)> = conn
        .prepare(&format!(
            "SELECT c.conversation_id, ({synced}) FROM conversation_counterparts c
         WHERE c.canonical_address=?1 AND c.counterparts=1 AND c.has_group=0 AND c.message_count>0
         AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=c.conversation_id)
         AND NOT {group} AND ({synced} OR {local})"
        ))?
        .query_map([address], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    if let [(id, true)] = rows.as_slice() {
        let id = parse(id)?;
        return Ok(eligible_rcs_target(conn, id)?.then_some(id));
    }
    Ok(None)
}

fn eligible_pair(
    conn: &Connection,
    target: ConversationId,
    source: ConversationId,
) -> Result<bool, Error> {
    if target == source {
        return Ok(false);
    }
    let Some(address) = canonical_address_of(conn, source)? else {
        return Ok(false);
    };
    if canonical_address_of(conn, target)?.as_deref() != Some(&address) {
        return Ok(false);
    }
    Ok((eligible(conn, source)? && eligible(conn, target)?)
        || (eligible_carrier_for_rcs_target(conn, source)?
            && eligible_rcs_target(conn, target)?
            && unique_rcs_target_for_address(conn, &address)? == Some(target)))
}

fn finish_merge(tx: &Connection, target: &str, source: &str, kind: MergeKind) -> Result<(), Error> {
    preserve_legacy_conflict(tx, target, source)?;
    let target_draft = crate::load_compose_draft(tx, "conversation_id", target)?;
    let source_draft = crate::load_compose_draft(tx, "conversation_id", source)?;
    match (target_draft, source_draft) {
        (Some(target_draft), Some(source_draft)) => {
            crate::draft_sync::preserve_conversation_merge_draft(
                tx,
                target_draft.draft_id,
                &source_draft,
            )?;
        }
        (None, Some(_)) => {
            tx.execute(
                "UPDATE compose_drafts SET conversation_id=? WHERE conversation_id=?",
                params![target, source],
            )?;
        }
        _ => {}
    }
    tx.execute("UPDATE drafts SET conversation_id=? WHERE conversation_id=? AND NOT EXISTS(SELECT 1 FROM drafts WHERE conversation_id=?)", params![target, source, target])?;
    if kind != MergeKind::OneToOne {
        tx.execute(
            "INSERT INTO conversation_merge_kinds(source_id,kind) SELECT source_id,?1 FROM conversation_merges WHERE target_id=?2 ON CONFLICT(source_id) DO UPDATE SET kind=excluded.kind",
            params![kind.code(), source],
        )?;
    }
    tx.execute(
        "INSERT INTO conversation_merge_kinds(source_id,kind) VALUES(?1,?2) ON CONFLICT(source_id) DO UPDATE SET kind=excluded.kind",
        params![source, kind.code()],
    )?;
    tx.execute(
        "UPDATE conversation_merges SET target_id=? WHERE target_id=?",
        params![target, source],
    )?;
    tx.execute("INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?) ON CONFLICT(source_id) DO UPDATE SET target_id=excluded.target_id", params![source, target])?;
    if kind == MergeKind::OneToOne {
        for table in [
            "addresses",
            "mms_thread_conversations",
            "banner_candidates",
            "sender_unblock_requests",
        ] {
            tx.execute(
                &format!("UPDATE {table} SET conversation_id=? WHERE conversation_id=?"),
                params![target, source],
            )?;
        }
    } else {
        // Group members never copy their addresses into the surviving conversation.
        tx.execute("DELETE FROM addresses WHERE conversation_id=?", [source])?;
        // Threads already recorded by an absorbed child stay owned by that child.
        tx.execute(
            "INSERT OR IGNORE INTO conversation_merge_moved_threads(source_id,source_device_id,source_generation,subscription_id,provider_thread_id)
             SELECT ?1,t.source_device_id,t.source_generation,t.subscription_id,t.provider_thread_id
             FROM mms_thread_conversations t
             WHERE t.conversation_id=?1
               AND NOT EXISTS(
                 SELECT 1 FROM conversation_merge_moved_threads m
                 WHERE m.source_device_id=t.source_device_id
                   AND m.source_generation=t.source_generation
                   AND m.subscription_id=t.subscription_id
                   AND m.provider_thread_id=t.provider_thread_id
               )",
            [source],
        )?;
        for table in [
            "mms_thread_conversations",
            "banner_candidates",
            "sender_unblock_requests",
        ] {
            tx.execute(
                &format!("UPDATE {table} SET conversation_id=? WHERE conversation_id=?"),
                params![target, source],
            )?;
        }
    }
    tx.execute("UPDATE compose_draft_redirects SET target_conversation_id=? WHERE target_conversation_id=?", params![target, source])?;
    tx.execute("UPDATE compose_draft_redirects SET conversation_id=? WHERE conversation_id=? AND forward_conversation=0", params![target, source])?;
    tx.execute("UPDATE compose_draft_redirects SET forward_conversation=0 WHERE conversation_id=? AND target_conversation_id=? AND forward_conversation=1", params![target, target])?;
    tx.execute(
        "INSERT OR REPLACE INTO provider_folder_writes SELECT ?1,folder,logical_revision,writer_device_id FROM provider_folder_writes WHERE conversation_id IN (?1,?2) ORDER BY logical_revision DESC,writer_device_id DESC LIMIT 1",
        params![target, source],
    )?;
    tx.execute(
        "DELETE FROM provider_folder_writes WHERE conversation_id=?",
        [source],
    )?;
    tx.execute(
        "UPDATE conversation_merge_jobs SET state='sweeping',cursor=0,member_id='' WHERE source_id=?",
        [source],
    )?;
    crate::duplicate_suppression::enqueue_dirty(tx, target)?;
    Ok(())
}

#[cfg(test)]
fn merge_pair(
    conn: &mut Connection,
    target: ConversationId,
    source: ConversationId,
) -> Result<(), Error> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    finish_merge(
        &tx,
        &target.to_string(),
        &source.to_string(),
        MergeKind::OneToOne,
    )?;
    tx.commit()?;
    Ok(())
}

fn preserve_legacy_conflict(conn: &Connection, target: &str, source: &str) -> Result<(), Error> {
    let read = |id: &str| -> Result<Option<(String, i64)>, Error> {
        Ok(conn
            .query_row(
                "SELECT content,revision FROM drafts WHERE conversation_id=?",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    };
    let (Some((target_text, target_revision)), Some((source_text, source_revision))) =
        (read(target)?, read(source)?)
    else {
        return Ok(());
    };
    let target_draft = match crate::load_compose_draft(conn, "conversation_id", target)? {
        Some(draft) => draft,
        None => {
            let id = crate::DraftId::new();
            conn.execute(
                "INSERT INTO compose_drafts(draft_id,conversation_id,text,recipients,attachment_ids,route,revision) VALUES(?,?,?,'[]','[]',NULL,?)",
                params![id.to_string(), target, target_text, target_revision],
            )?;
            crate::load_compose_draft(conn, "draft_id", &id.to_string())?.ok_or(Error::Database)?
        }
    };
    let legacy = crate::ComposeDraft {
        draft_id: crate::DraftId::new(),
        conversation_id: parse(source)?,
        text: source_text,
        recipients: Vec::new(),
        attachment_ids: Vec::new(),
        route: None,
        revision: u64::try_from(source_revision).map_err(|_| Error::Database)?,
        group_name: None,
    };
    crate::draft_sync::preserve_conversation_merge_draft(conn, target_draft.draft_id, &legacy)
}

fn merge_step(conn: &mut Connection) -> Result<bool, Error> {
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merge_jobs)",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let job: Option<(String, String, i64, String, String)> = tx.query_row(
        "SELECT source_id,target_id,cursor,state,member_id FROM conversation_merge_jobs ORDER BY CASE WHEN state='reverting' THEN 0 ELSE 1 END, source_id LIMIT 1",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).optional()?;
    let Some((source, mut target, mut cursor, mut state, mut member)) = job else {
        return Ok(false);
    };
    let mut kind = job_kind(&tx, &source)?;
    if state == "moving" && !eligible_pair_for_kind(&tx, kind, parse(&target)?, parse(&source)?)? {
        tx.execute(
            "UPDATE conversation_merge_jobs SET state='reverting',cursor=0,member_id='' WHERE source_id=?",
            [&source],
        )?;
        state = "reverting".into();
        cursor = 0;
        member.clear();
    }
    if state == "moving" {
        let retarget = match kind {
            MergeKind::OneToOne => {
                one_to_one_retarget(&tx, &source, &target)?.map(|next| (next, MergeKind::OneToOne))
            }
            MergeKind::GroupCarrier => group_carrier_retarget(&tx, &source, &target)?,
            MergeKind::GroupRcs => None,
        };
        if let Some((next_target, next_kind)) = retarget {
            target = next_target;
            cursor = 0;
            kind = next_kind;
            tx.execute(
                "INSERT INTO conversation_merge_job_kinds(source_id,kind) VALUES(?1,?2) ON CONFLICT(source_id) DO UPDATE SET kind=excluded.kind",
                params![source, kind.code()],
            )?;
            tx.execute(
                "UPDATE conversation_merge_jobs SET target_id=?,cursor=0,member_id='' WHERE source_id=?",
                params![target, source],
            )?;
            member.clear();
        }
    }
    let destination = if state == "reverting" {
        &source
    } else {
        &target
    };
    tx.execute(
        "INSERT OR IGNORE INTO conversation_merge_job_members(source_id,member_id) VALUES(?1,?1)",
        [&source],
    )?;
    if member.is_empty() {
        tx.execute(
            "INSERT OR IGNORE INTO conversation_merge_job_members(source_id,member_id)
             SELECT ?1,source_id FROM conversation_merges WHERE target_id=?1",
            [&source],
        )?;
        member = tx.query_row(
            "SELECT member_id FROM conversation_merge_job_members WHERE source_id=? ORDER BY member_id LIMIT 1",
            [&source],
            |row| row.get(0),
        )?;
    }
    let orders: Vec<i64> = {
        let mut query = tx.prepare(MERGE_MEMBER_PAGE_SQL)?;
        let rows = query.query_map(params![member, cursor, MERGE_MOVE_ROWS], |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    if let Some(&order) = orders.last() {
        tx.execute(
            "UPDATE messages SET effective_conversation_id=?1 WHERE conversation_id=?2 AND local_order>?3 AND local_order<=?4 AND effective_conversation_id<>?1",
            params![destination, member, cursor, order],
        )?;
        cursor = order;
    }
    if state == "moving" {
        let source_visible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.effective_conversation_id=? AND NOT EXISTS(SELECT 1 FROM send_cancellations c WHERE c.message_id=m.id AND c.state='confirmed'))",
            [&source], |row| row.get(0),
        )?;
        if !source_visible {
            finish_merge(&tx, &target, &source, kind)?;
            tx.commit()?;
            return Ok(true);
        }
    }
    let more_in_member: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages INDEXED BY messages_conversation WHERE conversation_id=? AND local_order>?)",
        params![member, cursor], |row| row.get(0),
    )?;
    if more_in_member {
        tx.execute(
            "UPDATE conversation_merge_jobs SET member_id=?,cursor=? WHERE source_id=?",
            params![member, cursor, source],
        )?;
    } else {
        let next: Option<String> = tx.query_row(
            "SELECT member_id FROM conversation_merge_job_members WHERE source_id=? AND member_id>? ORDER BY member_id LIMIT 1",
            params![source, member], |row| row.get(0),
        ).optional()?;
        if let Some(next) = next {
            tx.execute(
                "UPDATE conversation_merge_jobs SET member_id=?,cursor=0 WHERE source_id=?",
                params![next, source],
            )?;
        } else if state == "moving"
            || (state == "reverting"
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id=?1 AND effective_conversation_id<>?1)",
                [&source],
                |row| row.get::<_, bool>(0),
            )?)
            || (state == "sweeping"
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id=?)",
                [&source],
                |row| row.get::<_, bool>(0),
            )?)
        {
            // New source rows may have arrived in an earlier member while this pass advanced.
            tx.execute(
                "UPDATE conversation_merge_jobs SET member_id='',cursor=0 WHERE source_id=?",
                [&source],
            )?;
        } else {
            tx.execute(
                "DELETE FROM conversation_merge_job_members WHERE source_id=?",
                [&source],
            )?;
            tx.execute(
                "DELETE FROM conversation_merge_job_kinds WHERE source_id=?",
                [&source],
            )?;
            tx.execute(
                "DELETE FROM conversation_merge_jobs WHERE source_id=?",
                [&source],
            )?;
            crate::duplicate_suppression::enqueue_dirty(&tx, &target)?;
            if state == "reverting" {
                crate::duplicate_suppression::enqueue_dirty(&tx, &source)?;
            }
        }
    }
    tx.commit()?;
    Ok(true)
}

fn candidate_pair(conn: &Connection) -> Result<Option<(ConversationId, ConversationId)>, Error> {
    let addresses: Vec<String> = conn.prepare(
        "SELECT c.canonical_address FROM conversation_counterparts c
         WHERE c.counterparts=1 AND c.has_group=0 AND c.message_count>0 AND c.canonical_address LIKE '+%'
         AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=c.conversation_id)
         AND NOT EXISTS(SELECT 1 FROM conversation_merge_jobs j WHERE j.source_id=c.conversation_id)
         AND EXISTS(SELECT 1 FROM conversation_message_counts n WHERE n.conversation_id=c.conversation_id AND n.total=n.processed)
         AND NOT EXISTS(SELECT 1 FROM conversation_counterpart_messages u WHERE u.conversation_id=c.conversation_id AND u.unresolved=1)
         GROUP BY c.canonical_address HAVING COUNT(*)>=2 ORDER BY c.canonical_address"
    )?.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
    for address in addresses {
        if !valid_e164(&address) {
            continue;
        }
        let ids: Vec<String> = conn.prepare(
            "SELECT c.conversation_id FROM conversation_counterparts c WHERE c.canonical_address=?1
             AND c.counterparts=1 AND c.has_group=0 AND c.message_count>0
             AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=c.conversation_id)
             AND NOT EXISTS(SELECT 1 FROM conversation_merge_jobs j WHERE j.source_id=c.conversation_id)
             AND EXISTS(SELECT 1 FROM conversation_message_counts n WHERE n.conversation_id=c.conversation_id AND n.total=n.processed)
             ORDER BY c.conversation_id"
        )?.query_map([&address], |row| row.get(0))?.collect::<Result<_, _>>()?;
        if let Some(target) = unique_rcs_target_for_address(conn, &address)?
            && ids.iter().any(|id| *id == target.to_string())
        {
            for id in &ids {
                let source = parse(id)?;
                if source != target && eligible_carrier_for_rcs_target(conn, source)? {
                    return Ok(Some((target, source)));
                }
            }
        }
        let mut first = None;
        for id in &ids {
            let id = parse(id)?;
            if eligible(conn, id)? {
                if let Some(first) = first {
                    return Ok(Some((first, id)));
                }
                first = Some(id);
            }
        }
    }
    Ok(None)
}

const ACTIVE_RCS_LINK_STATES: &str = "'live','paused','proving'";
const RETAINED_RCS_LINK_STATES: &str = "'live','paused','proving','withdrawn'";

fn rcs_link_active_sql(conv_expr: &str, states: &str) -> String {
    format!(
        "(EXISTS(SELECT 1 FROM rcs_group_mapping g WHERE g.conversation_id={conv_expr} AND g.state IN ({states}))
          OR EXISTS(SELECT 1 FROM conversation_group_meta gm WHERE gm.conversation_id={conv_expr} AND gm.link_state IN ({states})))"
    )
}

fn merge_kind_sql(conn: &Connection, source_expr: &str) -> Result<String, Error> {
    if conversation_match::table_exists(conn, "conversation_merge_kinds")? {
        Ok(format!(
            "COALESCE((SELECT k.kind FROM conversation_merge_kinds k WHERE k.source_id={source_expr}),'one_to_one')"
        ))
    } else {
        Ok("'one_to_one'".into())
    }
}

fn backfill_pending(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE local_order>COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_counterpart_cursor'),0))",
        [],
        |row| row.get(0),
    )?)
}

fn group_merges_ready(conn: &Connection) -> Result<bool, Error> {
    Ok(
        conversation_match::table_exists(conn, "conversation_group_rosters")?
            && repair_is_complete(conn)?
            && !backfill_pending(conn)?
            && !group_roster_backfill_pending(conn)?
            && !stale_group_rosters_pending(conn)?
            && !dirty_target_rosters_pending(conn)?,
    )
}

fn eligible_carrier_group_core(
    conn: &Connection,
    id: ConversationId,
    allow_capture_mirror: bool,
) -> Result<Option<String>, Error> {
    let capture = if allow_capture_mirror {
        ""
    } else {
        "AND NOT EXISTS(SELECT 1 FROM rcs_mirror_ids r WHERE r.conversation_id=?1 AND r.source='capture')"
    };
    let synced = synced_rcs_one_to_one_sql("?1");
    let local = local_rcs_hold_sql("?1");
    let sql = format!(
        "SELECT g.roster_key FROM conversation_group_rosters g
         WHERE g.conversation_id=?1 AND g.roster_key IS NOT NULL AND g.member_count>=2
           AND g.carrier_only=1 AND g.message_count>0
           AND EXISTS(SELECT 1 FROM conversation_message_counts n WHERE n.conversation_id=?1 AND n.total=n.processed AND n.total=g.message_count)
           AND NOT EXISTS(SELECT 1 FROM conversation_group_message_rosters r WHERE r.conversation_id=?1 AND r.generation<?2)
           AND NOT EXISTS(SELECT 1 FROM rcs_group_mapping x WHERE x.conversation_id=?1)
           AND NOT EXISTS(SELECT 1 FROM conversation_group_meta x WHERE x.conversation_id=?1)
           AND NOT EXISTS(SELECT 1 FROM conversation_group_members x WHERE x.conversation_id=?1)
           AND NOT EXISTS(SELECT 1 FROM rcs_group_create_ledger x WHERE x.conversation_id=?1 AND x.state IN ('begun','pending','unknown','linked'))
           AND NOT {synced} AND NOT {local}
           {capture}"
    );
    Ok(conn
        .query_row(
            &sql,
            params![id.to_string(), group_roster_generation(conn)?],
            |row| row.get(0),
        )
        .optional()?)
}

fn eligible_carrier_group(
    conn: &Connection,
    id: ConversationId,
    allow_capture_mirror: bool,
) -> Result<Option<String>, Error> {
    let merged_away: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?1)",
        [id.to_string()],
        |row| row.get(0),
    )?;
    if merged_away {
        return Ok(None);
    }
    let Some(key) = eligible_carrier_group_core(conn, id, allow_capture_mirror)? else {
        return Ok(None);
    };
    let children: Vec<String> = conn
        .prepare("SELECT source_id FROM conversation_merges WHERE target_id=?1")?
        .query_map([id.to_string()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for child in children {
        let child_key = eligible_carrier_group_core(conn, parse(&child)?, allow_capture_mirror)?;
        if child_key.as_deref() != Some(key.as_str()) {
            return Ok(None);
        }
    }
    Ok(Some(key))
}

fn active_rcs_group_ids(conn: &Connection, roster_key: &str) -> Result<Vec<String>, Error> {
    let active = rcs_link_active_sql("t.conversation_id", ACTIVE_RCS_LINK_STATES);
    Ok(conn
        .prepare(&format!(
            "SELECT t.conversation_id FROM conversation_group_target_rosters t
             WHERE t.roster_key=?1 AND t.member_count>=2
               AND NOT EXISTS(SELECT 1 FROM conversation_merges cm WHERE cm.source_id=t.conversation_id)
               AND {active}
             ORDER BY t.conversation_id"
        ))?
        .query_map([roster_key], |row| row.get(0))?
        .collect::<Result<_, _>>()?)
}

fn unique_rcs_group_target_for_roster(
    conn: &Connection,
    roster_key: &str,
) -> Result<Option<ConversationId>, Error> {
    match active_rcs_group_ids(conn, roster_key)?.as_slice() {
        [id] => Ok(Some(parse(id)?)),
        _ => Ok(None),
    }
}

fn rcs_group_target_ready(conn: &Connection, id: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM conversation_merge_jobs WHERE source_id=?1)
         AND NOT EXISTS(SELECT 1 FROM conversation_message_counts WHERE conversation_id=?1 AND total<>processed)",
        [id],
        |row| row.get(0),
    )?)
}

fn eligible_group_rcs_target(
    conn: &Connection,
    target: ConversationId,
    roster_key: &str,
    allow_withdrawn: bool,
) -> Result<bool, Error> {
    let own_states = if allow_withdrawn {
        RETAINED_RCS_LINK_STATES
    } else {
        ACTIVE_RCS_LINK_STATES
    };
    let own_active = rcs_link_active_sql("?1", own_states);
    let other_active = rcs_link_active_sql("t.conversation_id", ACTIVE_RCS_LINK_STATES);
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM conversation_group_target_rosters own WHERE own.conversation_id=?1 AND own.roster_key=?2 AND own.member_count>=2)
               AND NOT EXISTS(SELECT 1 FROM conversation_merges cm WHERE cm.source_id=?1)
               AND {own_active}
               AND NOT EXISTS(
                 SELECT 1 FROM conversation_group_target_rosters t
                 WHERE t.conversation_id<>?1 AND t.roster_key=?2
                   AND NOT EXISTS(SELECT 1 FROM conversation_merges cm WHERE cm.source_id=t.conversation_id)
                   AND {other_active}
               )"
        ),
        params![target.to_string(), roster_key],
        |row| row.get(0),
    )?)
}

fn eligible_pair_for_kind(
    conn: &Connection,
    kind: MergeKind,
    target: ConversationId,
    source: ConversationId,
) -> Result<bool, Error> {
    if target == source {
        return Ok(false);
    }
    match kind {
        MergeKind::OneToOne => eligible_pair(conn, target, source),
        MergeKind::GroupRcs => match eligible_carrier_group(conn, source, true)? {
            Some(key) => eligible_group_rcs_target(conn, target, &key, false),
            None => Ok(false),
        },
        MergeKind::GroupCarrier => Ok(
            match (
                eligible_carrier_group(conn, source, false)?,
                eligible_carrier_group(conn, target, false)?,
            ) {
                (Some(source_key), Some(target_key)) => source_key == target_key,
                _ => false,
            },
        ),
    }
}

fn one_to_one_retarget(
    conn: &Connection,
    source: &str,
    target: &str,
) -> Result<Option<String>, Error> {
    let rcs_target = match canonical_address_of(conn, parse(source)?)? {
        Some(address) => unique_rcs_target_for_address(conn, &address)?,
        None => None,
    };
    let lower: Option<String> = if rcs_target.is_none() {
        conn.query_row(
            &format!("SELECT c.conversation_id FROM conversation_counterparts c
             WHERE c.canonical_address=(SELECT canonical_address FROM conversation_counterparts WHERE conversation_id=?1)
               AND c.conversation_id<?1 AND c.counterparts=1 AND c.carrier_only=1 AND c.has_group=0 AND c.message_count>0
               AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=c.conversation_id)
               AND NOT EXISTS(SELECT 1 FROM conversation_merge_jobs j WHERE j.source_id=c.conversation_id)
               AND NOT {}
               AND NOT EXISTS(SELECT 1 FROM conversation_counterpart_messages u WHERE u.conversation_id=c.conversation_id AND u.unresolved=1)
               AND EXISTS(SELECT 1 FROM conversation_message_counts n WHERE n.conversation_id=c.conversation_id AND n.total=n.processed)
             ORDER BY c.conversation_id LIMIT 1", excluded_rcs_or_group_sql("c.conversation_id")),
            [target], |row| row.get(0),
        ).optional()?
    } else {
        None
    };
    let rcs_retarget = if let Some(id) = rcs_target {
        let candidate = id.to_string();
        let ready: bool = conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM conversation_merge_jobs WHERE source_id=?1)
             AND EXISTS(SELECT 1 FROM conversation_message_counts WHERE conversation_id=?1 AND total=processed)",
            [&candidate], |row| row.get(0),
        )?;
        if candidate != target
            && candidate != source
            && ready
            && eligible_pair(conn, id, parse(source)?)?
        {
            Some(candidate)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(lower) = rcs_retarget.or(lower)
        && (rcs_target.is_some() || eligible(conn, parse(&lower)?)?)
    {
        return Ok(Some(lower));
    }
    Ok(None)
}

fn group_carrier_retarget(
    conn: &Connection,
    source: &str,
    target: &str,
) -> Result<Option<(String, MergeKind)>, Error> {
    let Some(roster_key) = eligible_carrier_group(conn, parse(source)?, false)? else {
        return Ok(None);
    };
    if let Some(rcs) = unique_rcs_group_target_for_roster(conn, &roster_key)? {
        let rcs_id = rcs.to_string();
        if rcs_id != target
            && rcs_id != source
            && rcs_group_target_ready(conn, &rcs_id)?
            && eligible_group_rcs_target(conn, rcs, &roster_key, false)?
        {
            return Ok(Some((rcs_id, MergeKind::GroupRcs)));
        }
    }
    let lower: Vec<String> = conn
        .prepare(
            "SELECT g.conversation_id FROM conversation_group_rosters g
             WHERE g.roster_key=?1 AND g.member_count>=2 AND g.carrier_only=1 AND g.message_count>0
               AND g.conversation_id<?2 AND g.conversation_id<>?3
               AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=g.conversation_id)
               AND NOT EXISTS(SELECT 1 FROM conversation_merge_jobs j WHERE j.source_id=g.conversation_id)
             ORDER BY g.conversation_id",
        )?
        .query_map(params![roster_key, target, source], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for id in lower {
        if eligible_carrier_group(conn, parse(&id)?, false)?.as_deref() == Some(roster_key.as_str())
        {
            return Ok(Some((id, MergeKind::GroupCarrier)));
        }
    }
    Ok(None)
}

fn group_rcs_candidate(
    conn: &Connection,
) -> Result<Option<(ConversationId, ConversationId)>, Error> {
    let carriers: Vec<(String, String)> = conn
        .prepare(
            "SELECT g.conversation_id,g.roster_key FROM conversation_group_rosters g
             WHERE g.roster_key IS NOT NULL AND g.member_count>=2 AND g.carrier_only=1 AND g.message_count>0
               AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=g.conversation_id)
               AND NOT EXISTS(SELECT 1 FROM conversation_merge_jobs j WHERE j.source_id=g.conversation_id)
             ORDER BY g.roster_key,g.conversation_id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (source_id, roster_key) in carriers {
        let Some(target) = unique_rcs_group_target_for_roster(conn, &roster_key)? else {
            continue;
        };
        let source = parse(&source_id)?;
        if target == source || !rcs_group_target_ready(conn, &target.to_string())? {
            continue;
        }
        if eligible_carrier_group(conn, source, true)?.as_deref() == Some(roster_key.as_str()) {
            return Ok(Some((target, source)));
        }
    }
    Ok(None)
}

fn group_carrier_candidate(
    conn: &Connection,
) -> Result<Option<(ConversationId, ConversationId)>, Error> {
    let keys: Vec<String> = conn
        .prepare(
            "SELECT roster_key FROM conversation_group_rosters
             WHERE roster_key IS NOT NULL AND member_count>=2 AND carrier_only=1 AND message_count>0
             GROUP BY roster_key HAVING COUNT(*)>=2 ORDER BY roster_key",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for roster_key in keys {
        // An active RCS group with this roster takes its carriers through `group_rcs` instead.
        if !active_rcs_group_ids(conn, &roster_key)?.is_empty() {
            continue;
        }
        let ids: Vec<String> = conn
            .prepare(
                "SELECT g.conversation_id FROM conversation_group_rosters g
                 WHERE g.roster_key=?1 AND g.member_count>=2 AND g.carrier_only=1 AND g.message_count>0
                   AND NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=g.conversation_id)
                   AND NOT EXISTS(SELECT 1 FROM conversation_merge_jobs j WHERE j.source_id=g.conversation_id)
                 ORDER BY g.conversation_id",
            )?
            .query_map([&roster_key], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut eligible = Vec::new();
        for id in ids {
            let id = parse(&id)?;
            if eligible_carrier_group(conn, id, false)?.as_deref() == Some(roster_key.as_str()) {
                eligible.push(id);
                if let [first, second] = eligible.as_slice() {
                    return Ok(Some((*first, *second)));
                }
            }
        }
    }
    Ok(None)
}

fn candidate_pair_with_kind(
    conn: &Connection,
) -> Result<Option<(ConversationId, ConversationId, MergeKind)>, Error> {
    if let Some((target, source)) = candidate_pair(conn)? {
        return Ok(Some((target, source, MergeKind::OneToOne)));
    }
    if !group_merges_ready(conn)? {
        return Ok(None);
    }
    if let Some((target, source)) = group_rcs_candidate(conn)? {
        return Ok(Some((target, source, MergeKind::GroupRcs)));
    }
    Ok(group_carrier_candidate(conn)?
        .map(|(target, source)| (target, source, MergeKind::GroupCarrier)))
}

fn resummarize_unresolved(conn: &mut Connection) -> Result<bool, Error> {
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_counterpart_messages WHERE unresolved=1 AND generation<COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_mms_generation'),0))",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let generation = crate::get_meta(&tx, "conversation_mms_generation")?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let rows: Vec<(String, String)> = {
        let mut query = tx.prepare(
            "SELECT m.id,m.payload FROM conversation_counterpart_messages u JOIN messages m ON m.id=u.message_id WHERE u.unresolved=1 AND u.generation<? ORDER BY u.generation LIMIT ?",
        )?;
        let rows = query.query_map(params![generation, UNRESOLVED_RESUMMARIZE_ROWS], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        tx.commit()?;
        return Ok(false);
    }
    for (id, payload) in rows {
        let message: MessagePayload = crate::decode(payload.as_bytes())?;
        tx.execute(
            "DELETE FROM conversation_counterpart_messages WHERE message_id=?",
            [&id],
        )?;
        summarize(&tx, &message)?;
    }
    tx.commit()?;
    Ok(true)
}

fn backfill_step(conn: &mut Connection) -> Result<bool, Error> {
    if !backfill_pending(conn)? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let cursor = crate::get_meta(&tx, "conversation_counterpart_cursor")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    // Metadata-only scan: summarized rows cost no payload read and do not count toward
    // `BACKFILL_ROWS`, so a long summarized run cannot stall the cursor.
    let mut last_order: Option<i64> = None;
    let mut unsummarized_orders: Vec<i64> = Vec::new();
    {
        let mut scan = tx.prepare(
            "SELECT m.local_order,
                    EXISTS(SELECT 1 FROM conversation_counterpart_messages c WHERE c.message_id=m.id)
             FROM messages m
             WHERE m.local_order>?
             ORDER BY m.local_order
             LIMIT ?",
        )?;
        let mut scanned = scan.query(params![cursor, BACKFILL_SKIP_ROWS])?;
        while let Some(row) = scanned.next()? {
            let local_order: i64 = row.get(0)?;
            let summarized: bool = row.get(1)?;
            last_order = Some(local_order);
            if !summarized {
                unsummarized_orders.push(local_order);
                if unsummarized_orders.len() == BACKFILL_ROWS as usize {
                    break;
                }
            }
        }
    }
    let Some(last_order) = last_order else {
        tx.commit()?;
        return Ok(false);
    };
    let mut group_rosters: Option<bool> = None;
    let mut dirtied = false;
    if !unsummarized_orders.is_empty() {
        // At most one payload is buffered at a time.
        let mut load_row =
            tx.prepare("SELECT payload, id, conversation_id FROM messages WHERE local_order=?1")?;
        for order in unsummarized_orders {
            let (payload, message_id, conversation_id): (String, String, String) =
                load_row.query_row([order], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            match crate::decode::<MessagePayload>(payload.as_bytes()) {
                Ok(message) => summarize(&tx, &message)?,
                Err(_) => {
                    let has_rosters = match group_rosters {
                        Some(value) => value,
                        None => {
                            let value = conversation_match::table_exists(
                                &tx,
                                "conversation_group_message_rosters",
                            )?;
                            group_rosters = Some(value);
                            value
                        }
                    };
                    if has_rosters {
                        dirtied |= record_group_message_roster(
                            &tx,
                            &message_id,
                            &conversation_id,
                            None,
                            false,
                            GROUP_ROSTER_INVARIANT_GENERATION,
                        )?;
                    }
                    if tx.execute(
                        "INSERT OR IGNORE INTO conversation_counterpart_messages(message_id,conversation_id) VALUES(?,?)",
                        params![message_id, conversation_id],
                    )? != 0
                    {
                        tx.execute(
                            "INSERT INTO conversation_counterparts(conversation_id,canonical_address,counterparts,carrier_only,has_group,message_count) VALUES(?,NULL,0,0,1,1)
                             ON CONFLICT(conversation_id) DO UPDATE SET carrier_only=0,has_group=1,message_count=message_count+1",
                            [&conversation_id],
                        )?;
                    }
                }
            }
        }
    }
    if dirtied {
        crate::set_meta(&tx, "conversation_merge_dirty", "1")?;
    }
    crate::set_meta(
        &tx,
        "conversation_counterpart_cursor",
        &last_order.to_string(),
    )?;
    tx.commit()?;
    Ok(true)
}

const GROUP_TARGET_ROSTER_DRAIN_ROWS: i64 = 64;

fn group_roster_generation(conn: &Connection) -> Result<i64, Error> {
    Ok(
        crate::get_meta(conn, "conversation_group_roster_generation")?
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0),
    )
}

fn vault_own_addresses(conn: &Connection, region: &str) -> Result<BTreeSet<String>, Error> {
    if !conversation_match::table_exists(conn, "mms_own_addresses")? {
        return Ok(BTreeSet::new());
    }
    let mut statement = conn.prepare("SELECT address FROM mms_own_addresses")?;
    let addresses = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(addresses
        .iter()
        .map(|address| conversation_match::canonical_address(address, Some(region)))
        .collect())
}

/// Strict own-number equality for group roster attribution: both sides must be valid E.164 and
/// equal after canonicalization. Suffix-only matches across countries are rejected.
fn canonical_group_own_address(own: &str, participant: &str, region: Option<&str>) -> bool {
    let own = conversation_match::canonical_address(own, region);
    let participant = conversation_match::canonical_address(participant, region);
    valid_e164(&own) && valid_e164(&participant) && own == participant
}

/// Returns the group roster of one MMS message after stripping only the capturing SIM's number.
/// The flag is `is_carrier`; `None` means the message cannot prove a group roster.
fn group_roster_for_message(
    conn: &Connection,
    message: &MessagePayload,
    region: &str,
    own_cache: &mut conversation_match::OwnAddressCache,
    all_own: &BTreeSet<String>,
) -> Result<(Option<String>, bool), Error> {
    let is_carrier = message.transport != Transport::Rcs && !message.rcs_capture;
    if !is_carrier || message.transport != Transport::Mms {
        return Ok((None, is_carrier));
    }
    let own = match &message.mms_context {
        Some(context) => conversation_match::cached_own_address(
            conn,
            &message.source_device_id,
            &context.subscription_id,
            own_cache,
        )?,
        None => None,
    };
    let region = Some(region);
    let participants: Vec<&String> = match message.direction {
        Direction::Incoming => {
            let Some(own) = own.as_deref() else {
                return Ok((None, is_carrier));
            };
            let participants: Vec<&String> = message
                .sender_address
                .iter()
                .chain(message.recipients.iter())
                .collect();
            if !participants
                .iter()
                .any(|address| canonical_group_own_address(own, address, region))
            {
                return Ok((None, is_carrier));
            }
            participants
        }
        Direction::Outgoing => message.recipients.iter().collect(),
    };
    let remaining: BTreeSet<String> = participants
        .into_iter()
        .filter(|address| {
            own.as_deref()
                .is_none_or(|own| !canonical_group_own_address(own, address, region))
        })
        .map(|address| conversation_match::canonical_address(address, region))
        .collect();
    // Another vault phone in the roster means this thread cannot be attributed to one SIM.
    if remaining
        .iter()
        .any(|address| !valid_e164(address) || all_own.contains(address))
        || remaining.len() < 2
    {
        return Ok((None, is_carrier));
    }
    Ok((Some(encode_roster_key(&remaining)), is_carrier))
}

fn upsert_group_message_roster(
    conn: &Connection,
    message_id: &str,
    conversation_id: &str,
    roster_key: Option<&str>,
    is_carrier: bool,
    generation: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO conversation_group_message_rosters(message_id,conversation_id,roster_key,is_carrier,generation) VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(message_id) DO UPDATE SET conversation_id=excluded.conversation_id, roster_key=excluded.roster_key, is_carrier=excluded.is_carrier, generation=excluded.generation",
        params![message_id, conversation_id, roster_key, is_carrier, generation],
    )?;
    Ok(())
}

/// Records one group roster row. A new message updates the roster aggregate in O(1); an existing
/// message is rewritten and the whole conversation roster is recomputed. Returns `true` when the
/// row was inserted or its classification changed, and `false` when only its generation moved.
/// Callers mark `conversation_merge_dirty` themselves.
fn record_group_message_roster(
    conn: &Connection,
    message_id: &str,
    conversation_id: &str,
    roster_key: Option<&str>,
    is_carrier: bool,
    generation: i64,
) -> Result<bool, Error> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO conversation_group_message_rosters(message_id,conversation_id,roster_key,is_carrier,generation) VALUES(?1,?2,?3,?4,?5)",
        params![message_id, conversation_id, roster_key, is_carrier, generation],
    )?;
    if inserted != 0 {
        let member_count = roster_key.map_or(0, |key| key.split(',').count() as i64);
        conn.execute(
            "INSERT INTO conversation_group_rosters(conversation_id,roster_key,member_count,carrier_only,message_count)
             VALUES(?1,?2,?3,?4,1)
             ON CONFLICT(conversation_id) DO UPDATE SET
               roster_key = CASE WHEN conversation_group_rosters.roster_key IS NOT NULL AND excluded.roster_key IS NOT NULL AND conversation_group_rosters.roster_key = excluded.roster_key THEN conversation_group_rosters.roster_key ELSE NULL END,
               member_count = CASE WHEN conversation_group_rosters.roster_key IS NOT NULL AND excluded.roster_key IS NOT NULL AND conversation_group_rosters.roster_key = excluded.roster_key THEN conversation_group_rosters.member_count ELSE 0 END,
               carrier_only = conversation_group_rosters.carrier_only AND excluded.carrier_only,
               message_count = conversation_group_rosters.message_count + 1",
            params![conversation_id, roster_key, member_count, is_carrier],
        )?;
        return Ok(true);
    }
    // A late SIM pass often rewrites a row to its current values; skip the aggregate scan then.
    let changed = conn.execute(
        "UPDATE conversation_group_message_rosters
         SET conversation_id=?2, roster_key=?3, is_carrier=?4, generation=?5
         WHERE message_id=?1
           AND (conversation_id IS NOT ?2 OR roster_key IS NOT ?3 OR is_carrier IS NOT ?4)",
        params![
            message_id,
            conversation_id,
            roster_key,
            is_carrier,
            generation
        ],
    )?;
    if changed != 0 {
        refresh_conversation_group_roster(conn, conversation_id)?;
        return Ok(true);
    }
    conn.execute(
        "UPDATE conversation_group_message_rosters SET generation=?2 WHERE message_id=?1 AND generation<>?2",
        params![message_id, generation],
    )?;
    Ok(false)
}

fn refresh_conversation_group_roster(
    conn: &Connection,
    conversation_id: &str,
) -> Result<(), Error> {
    let (total, non_null, min_key, max_key, min_carrier): (
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<i64>,
    ) = conn.query_row(
        "SELECT COUNT(*), COUNT(roster_key), MIN(roster_key), MAX(roster_key), MIN(is_carrier) FROM conversation_group_message_rosters WHERE conversation_id = ?1",
        [conversation_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )?;
    if total == 0 {
        conn.execute(
            "DELETE FROM conversation_group_rosters WHERE conversation_id = ?1",
            [conversation_id],
        )?;
    } else {
        let uniform = non_null == total && min_key.is_some() && min_key == max_key;
        let roster_key = if uniform { min_key } else { None };
        let member_count = roster_key
            .as_deref()
            .map_or(0, |key| key.split(',').count() as i64);
        let carrier_only = min_carrier == Some(1);
        conn.execute(
            "INSERT INTO conversation_group_rosters(conversation_id,roster_key,member_count,carrier_only,message_count) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(conversation_id) DO UPDATE SET roster_key=excluded.roster_key, member_count=excluded.member_count, carrier_only=excluded.carrier_only, message_count=excluded.message_count",
            params![conversation_id, roster_key, member_count, carrier_only, total],
        )?;
    }
    Ok(())
}

/// Carrier MMS is the only group row kind whose roster depends on the vault's own addresses and
/// contact books; every other kind classifies the same way for all time.
fn is_carrier_mms(message: &MessagePayload) -> bool {
    message.transport == Transport::Mms && !message.rcs_capture
}

/// Roster classification for a stored message: `(roster_key, is_carrier, invariant)`. `invariant`
/// is true when the result cannot change with the vault's own addresses or contacts, so the row
/// takes `GROUP_ROSTER_INVARIANT_GENERATION`. `all_own` is loaded only for carrier MMS.
fn stored_group_roster(
    conn: &Connection,
    message: &MessagePayload,
    region: &str,
    own_cache: &mut conversation_match::OwnAddressCache,
    all_own: &mut Option<BTreeSet<String>>,
) -> Result<(Option<String>, bool, bool), Error> {
    if !is_carrier_mms(message) {
        let is_carrier = message.transport != Transport::Rcs && !message.rcs_capture;
        return Ok((None, is_carrier, true));
    }
    if all_own.is_none() {
        *all_own = Some(vault_own_addresses(conn, region)?);
    }
    let own = all_own.as_ref().ok_or(Error::Database)?;
    let (roster_key, is_carrier) = group_roster_for_message(conn, message, region, own_cache, own)?;
    Ok((roster_key, is_carrier, false))
}

fn dirty_target_rosters_pending(conn: &Connection) -> Result<bool, Error> {
    if !conversation_match::table_exists(conn, "conversation_group_target_roster_dirty")? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_group_target_roster_dirty)",
        [],
        |row| row.get(0),
    )?)
}

fn drain_dirty_target_rosters(conn: &mut Connection) -> Result<bool, Error> {
    if !dirty_target_rosters_pending(conn)? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let conversation_ids: Vec<String> = {
        let mut query = tx.prepare(
            "SELECT conversation_id FROM conversation_group_target_roster_dirty ORDER BY conversation_id LIMIT ?",
        )?;
        let rows = query.query_map([GROUP_TARGET_ROSTER_DRAIN_ROWS], |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for conversation_id in &conversation_ids {
        sync_group_target_roster_id(&tx, conversation_id, true)?;
    }
    tx.commit()?;
    Ok(true)
}

fn group_roster_backfill_pending(conn: &Connection) -> Result<bool, Error> {
    Ok(
        conversation_match::table_exists(conn, "conversation_group_message_rosters")?
            && crate::get_meta(conn, "conversation_group_rosters_v1")?.as_deref() == Some("1")
            && crate::get_meta(conn, "conversation_group_roster_backfill_done")?.as_deref()
                != Some("1"),
    )
}

fn group_roster_backfill_step(conn: &mut Connection) -> Result<bool, Error> {
    if !group_roster_backfill_pending(conn)? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let cursor = crate::get_meta(&tx, "conversation_group_roster_cursor")?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let rows: Vec<(i64, String, String, String)> = {
        let mut query = tx.prepare(
            "SELECT local_order,payload,id,conversation_id FROM messages WHERE local_order>? ORDER BY local_order LIMIT ?",
        )?;
        let rows = query.query_map(params![cursor, BACKFILL_ROWS], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        crate::set_meta(&tx, "conversation_group_roster_backfill_done", "1")?;
        // A finished backfill can make carrier groups eligible for the first time, so the next pass
        // must reevaluate merges unless nothing is pending and no candidate pair exists.
        let dirty = if !backfill_pending(&tx)?
            && !dirty_target_rosters_pending(&tx)?
            && !stale_group_rosters_pending(&tx)?
            && candidate_pair_with_kind(&tx)?.is_none()
        {
            "0"
        } else {
            "1"
        };
        crate::set_meta(&tx, "conversation_merge_dirty", dirty)?;
        tx.commit()?;
        return Ok(true);
    }
    let last_order = rows.last().map(|row| row.0).ok_or(Error::Database)?;
    let region = conversation_match::identity_region(&tx)?;
    let generation = group_roster_generation(&tx)?;
    let mut all_own: Option<BTreeSet<String>> = None;
    let mut own_cache = conversation_match::OwnAddressCache::new();
    let mut dirtied = false;
    for (_, payload, message_id, conversation_id) in rows {
        let (roster_key, is_carrier, invariant) =
            match crate::decode::<MessagePayload>(payload.as_bytes()) {
                Ok(message) => {
                    stored_group_roster(&tx, &message, &region, &mut own_cache, &mut all_own)?
                }
                Err(_) => (None, false, true),
            };
        let row_generation = if invariant {
            GROUP_ROSTER_INVARIANT_GENERATION
        } else {
            generation
        };
        dirtied |= record_group_message_roster(
            &tx,
            &message_id,
            &conversation_id,
            roster_key.as_deref(),
            is_carrier,
            row_generation,
        )?;
    }
    if dirtied {
        crate::set_meta(&tx, "conversation_merge_dirty", "1")?;
    }
    crate::set_meta(
        &tx,
        "conversation_group_roster_cursor",
        &last_order.to_string(),
    )?;
    tx.commit()?;
    Ok(true)
}

fn stale_group_rosters_pending(conn: &Connection) -> Result<bool, Error> {
    if !conversation_match::table_exists(conn, "conversation_group_message_rosters")? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_group_message_rosters WHERE generation < COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_group_roster_generation'), 0))",
        [],
        |row| row.get(0),
    )?)
}

fn conversation_has_stale_group_rosters(
    conn: &Connection,
    conversation_id: &str,
    generation: i64,
) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_group_message_rosters WHERE conversation_id=?1 AND generation<?2)",
        params![conversation_id, generation],
        |row| row.get(0),
    )?)
}

fn resummarize_stale_group_rosters(conn: &mut Connection) -> Result<bool, Error> {
    if !stale_group_rosters_pending(conn)? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let generation = group_roster_generation(&tx)?;
    let rows: Vec<(String, String, Option<String>)> = {
        let mut query = tx.prepare(
            "SELECT r.message_id,r.conversation_id,m.payload FROM conversation_group_message_rosters r LEFT JOIN messages m ON m.id=r.message_id WHERE r.generation<?1 ORDER BY r.generation,r.conversation_id,r.message_id LIMIT ?2",
        )?;
        let rows = query.query_map(params![generation, UNRESOLVED_RESUMMARIZE_ROWS], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        tx.commit()?;
        return Ok(false);
    }
    let region = conversation_match::identity_region(&tx)?;
    let mut all_own: Option<BTreeSet<String>> = None;
    let mut own_cache = conversation_match::OwnAddressCache::new();
    let mut touched = BTreeSet::new();
    for (message_id, conversation_id, payload) in rows {
        touched.insert(conversation_id.clone());
        let Some(payload) = payload else {
            tx.execute(
                "DELETE FROM conversation_group_message_rosters WHERE message_id=?1",
                [&message_id],
            )?;
            continue;
        };
        let (roster_key, is_carrier, invariant) =
            match crate::decode::<MessagePayload>(payload.as_bytes()) {
                Ok(message) => {
                    stored_group_roster(&tx, &message, &region, &mut own_cache, &mut all_own)?
                }
                Err(_) => (None, false, true),
            };
        let row_generation = if invariant {
            GROUP_ROSTER_INVARIANT_GENERATION
        } else {
            generation
        };
        upsert_group_message_roster(
            &tx,
            &message_id,
            &conversation_id,
            roster_key.as_deref(),
            is_carrier,
            row_generation,
        )?;
    }
    let unmerge_dirty = conversation_match::table_exists(&tx, "conversation_unmerge_dirty")?
        && conversation_match::table_exists(&tx, "conversation_merges")?;
    for conversation_id in &touched {
        // Refresh the aggregate once a conversation has no stale rows left, not once per batch.
        if !conversation_has_stale_group_rosters(&tx, conversation_id, generation)? {
            refresh_conversation_group_roster(&tx, conversation_id)?;
            if unmerge_dirty {
                tx.execute(
                    "INSERT INTO conversation_unmerge_dirty(source_id)
                     SELECT source_id FROM conversation_merges WHERE source_id=?1 OR target_id=?1
                     ON CONFLICT(source_id) DO NOTHING",
                    [conversation_id],
                )?;
            }
        }
    }
    crate::set_meta(&tx, "conversation_merge_dirty", "1")?;
    tx.commit()?;
    Ok(true)
}

fn backfill_ready(conn: &Connection) -> Result<bool, Error> {
    Ok(
        crate::get_meta(conn, "compaction_backfill_complete")?.as_deref() == Some("1")
            && !conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM compaction_backfill_skipped)",
                [],
                |r| r.get::<_, bool>(0),
            )?,
    )
}

pub(crate) fn repair_rcs_merges(conn: &Connection) -> Result<(), Error> {
    if crate::get_meta(conn, "conversation_merge_rcs_repair_v1")?.as_deref() == Some("1") {
        return Ok(());
    }
    conn.execute_batch("SAVEPOINT repair_rcs_merges")?;
    let result = (|| -> Result<(), Error> {
        let before = conn.total_changes();
        type LinkRepairRow = (String, String, String, i64, i64, i64, i64, String);
        type MetadataRepairRow = (
            String,
            String,
            Option<i64>,
            i64,
            i64,
            String,
            String,
            i64,
            String,
        );
        let links: Vec<LinkRepairRow> = conn.prepare(
            "SELECT e.gateway_device_id,e.conversation_id,e.eligibility,e.feature_bits,e.mapping_revision,e.observed_at_ms,e.producer_sequence,f.identity
             FROM rcs_link_eligibility_projection e JOIN compaction_frontier f ON f.producer_device_id=e.gateway_device_id AND f.source_sequence=e.producer_sequence
             WHERE f.identity LIKE 'rcs-link-eligibility:%'
             AND EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=e.conversation_id OR m.target_id=e.conversation_id)"
        )?.query_map([], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?)))?.collect::<Result<_, _>>()?;
        let links: Vec<_> = links
            .into_iter()
            .filter_map(
                |(gateway, old, eligibility, bits, revision, observed, sequence, identity)| {
                    let original = identity
                        .strip_prefix(&format!("rcs-link-eligibility:{gateway}:"))
                        .and_then(|id| id.parse::<ConversationId>().ok())?;
                    (original.to_string() != old).then_some((
                        gateway,
                        old,
                        eligibility,
                        bits,
                        revision,
                        observed,
                        sequence,
                        original,
                    ))
                },
            )
            .collect();
        let mut affected = Vec::new();
        for (gateway, old, _, _, _, _, sequence, _) in &links {
            conn.execute("DELETE FROM rcs_link_eligibility_projection WHERE gateway_device_id=?1 AND conversation_id=?2 AND producer_sequence=?3", params![gateway, old, sequence])?;
            affected.push(old.clone());
        }
        for (gateway, _, eligibility, bits, revision, observed, sequence, original) in links {
            conn.execute(
                "INSERT INTO rcs_link_eligibility_projection(gateway_device_id,conversation_id,eligibility,feature_bits,mapping_revision,observed_at_ms,producer_sequence)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(gateway_device_id,conversation_id) DO UPDATE SET eligibility=excluded.eligibility,feature_bits=excluded.feature_bits,mapping_revision=excluded.mapping_revision,observed_at_ms=excluded.observed_at_ms,producer_sequence=excluded.producer_sequence
                 WHERE excluded.mapping_revision>rcs_link_eligibility_projection.mapping_revision OR (excluded.mapping_revision=rcs_link_eligibility_projection.mapping_revision AND excluded.producer_sequence>rcs_link_eligibility_projection.producer_sequence)",
                params![gateway, original.to_string(), eligibility, bits, revision, observed, sequence])?;
            if eligibility == "eligible" {
                mark_rcs_reported(conn, original)?;
            }
            crate::reactions::settle_staged_message_reactions(conn, original, parse(&gateway)?)?;
        }
        let metadata: Vec<MetadataRepairRow> = conn.prepare(
            "SELECT r.conversation_id,r.transport,r.rcs_encryption,r.rcs_history_gap,r.logical_revision,r.writer_device_id,r.producer_device_id,r.source_sequence,f.identity FROM rcs_conversation_metadata r JOIN compaction_frontier f ON f.producer_device_id=r.producer_device_id AND f.source_sequence=r.source_sequence
             WHERE f.identity LIKE 'rcs-conversation-metadata:%'
             AND EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=r.conversation_id OR m.target_id=r.conversation_id)"
        )?.query_map([], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?)))?.collect::<Result<_, _>>()?;
        let metadata: Vec<_> = metadata
            .into_iter()
            .filter_map(
                |(
                    old,
                    transport,
                    encryption,
                    gap,
                    revision,
                    writer,
                    producer,
                    sequence,
                    identity,
                )| {
                    let original = identity
                        .strip_prefix("rcs-conversation-metadata:")
                        .and_then(|id| id.parse::<ConversationId>().ok())?;
                    (original.to_string() != old).then_some((
                        old, transport, encryption, gap, revision, writer, producer, sequence,
                        original,
                    ))
                },
            )
            .collect();
        for (old, _, _, _, _, _, producer, sequence, _) in &metadata {
            conn.execute("DELETE FROM rcs_conversation_metadata WHERE conversation_id=?1 AND producer_device_id=?2 AND source_sequence=?3", params![old, producer, sequence])?;
            affected.push(old.clone());
        }
        for (_, transport, encryption, gap, revision, writer, producer, sequence, original) in
            metadata
        {
            conn.execute(
                "INSERT INTO rcs_conversation_metadata(conversation_id,transport,rcs_encryption,rcs_history_gap,logical_revision,writer_device_id,producer_device_id,source_sequence)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(conversation_id) DO UPDATE SET transport=excluded.transport,rcs_encryption=excluded.rcs_encryption,rcs_history_gap=excluded.rcs_history_gap,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,producer_device_id=excluded.producer_device_id,source_sequence=excluded.source_sequence
                 WHERE excluded.logical_revision>rcs_conversation_metadata.logical_revision OR (excluded.logical_revision=rcs_conversation_metadata.logical_revision AND excluded.writer_device_id>rcs_conversation_metadata.writer_device_id)",
                params![original.to_string(), transport, encryption, gap, revision, writer, producer, sequence])?;
        }
        let ready = backfill_ready(conn)?;
        if ready {
            let purged: Vec<String> = conn.prepare(
            "SELECT e.conversation_id FROM rcs_link_eligibility_projection e WHERE EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=e.conversation_id OR m.target_id=e.conversation_id)
             AND NOT EXISTS(SELECT 1 FROM compaction_frontier f WHERE f.producer_device_id=e.gateway_device_id AND f.source_sequence=e.producer_sequence AND f.identity=('rcs-link-eligibility:'||e.gateway_device_id||':'||e.conversation_id))"
        )?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            conn.execute("DELETE FROM rcs_link_eligibility_projection AS e WHERE EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=e.conversation_id OR m.target_id=e.conversation_id)
             AND NOT EXISTS(SELECT 1 FROM compaction_frontier f WHERE f.producer_device_id=e.gateway_device_id AND f.source_sequence=e.producer_sequence AND f.identity=('rcs-link-eligibility:'||e.gateway_device_id||':'||e.conversation_id))", [])?;
            affected.extend(purged);
            conn.execute("DELETE FROM rcs_conversation_metadata AS r WHERE EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=r.conversation_id OR m.target_id=r.conversation_id)
             AND NOT EXISTS(SELECT 1 FROM compaction_frontier f WHERE f.producer_device_id=r.producer_device_id AND f.source_sequence=r.source_sequence AND f.identity=('rcs-conversation-metadata:'||r.conversation_id))", [])?;
            conn.execute(
                "DELETE FROM metadata WHERE k LIKE 'conversation_rcs_reported:%'
                 AND substr(k, 27) IN (SELECT source_id FROM conversation_merges UNION SELECT target_id FROM conversation_merges)
                 AND NOT EXISTS(SELECT 1 FROM messages m JOIN rcs_message_status s ON s.message_id=m.id WHERE m.conversation_id=substr(metadata.k, 27) AND s.rcs_reported<>0)
                 AND NOT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection e WHERE e.conversation_id=substr(metadata.k, 27) AND e.eligibility='eligible')",
                [],
            )?;
            conn.execute("INSERT OR IGNORE INTO metadata(k,v) SELECT 'conversation_rcs_reported:'||conversation_id,'1' FROM rcs_link_eligibility_projection WHERE eligibility='eligible'", [])?;
        } else {
            conn.execute("INSERT OR IGNORE INTO metadata(k,v) SELECT 'conversation_rcs_reported:'||e.conversation_id,'1' FROM rcs_link_eligibility_projection e WHERE e.eligibility='eligible' AND (NOT EXISTS(SELECT 1 FROM conversation_merges m WHERE m.source_id=e.conversation_id OR m.target_id=e.conversation_id) OR EXISTS(SELECT 1 FROM compaction_frontier f WHERE f.producer_device_id=e.gateway_device_id AND f.source_sequence=e.producer_sequence AND f.identity=('rcs-link-eligibility:'||e.gateway_device_id||':'||e.conversation_id)))", [])?;
        }
        for id in affected {
            conn.execute("DELETE FROM metadata WHERE k=('conversation_rcs_reported:'||?1) AND NOT EXISTS(SELECT 1 FROM messages m JOIN rcs_message_status s ON s.message_id=m.id WHERE m.conversation_id=?1 AND s.rcs_reported<>0) AND NOT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection e WHERE e.conversation_id=?1 AND e.eligibility='eligible')", [&id])?;
        }
        conn.execute("INSERT OR IGNORE INTO metadata(k,v) SELECT 'conversation_rcs_reported:'||m.conversation_id,'1' FROM messages m JOIN rcs_message_status s ON s.message_id=m.id WHERE s.rcs_reported<>0", [])?;
        if ready {
            crate::set_meta(conn, "conversation_merge_rcs_repair_v1", "1")?;
        }
        if conn.total_changes() != before || pending_unmerge(conn)?.is_some() {
            crate::set_meta(conn, "conversation_merge_dirty", "1")?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            conn.execute_batch("RELEASE repair_rcs_merges")?;
            Ok(())
        }
        Err(error) => {
            conn.execute_batch("ROLLBACK TO repair_rcs_merges; RELEASE repair_rcs_merges")?;
            Err(error)
        }
    }
}

fn pre_repair_unmerge_excluded_sql(id_expr: &str) -> String {
    format!("(
        EXISTS(SELECT 1 FROM rcs_mirror_ids r WHERE r.conversation_id={id_expr})
        OR EXISTS(SELECT 1 FROM rcs_conversation_mappings r WHERE r.peppy_conversation_id={id_expr} AND r.invalidated_at_ms IS NULL)
        OR EXISTS(SELECT 1 FROM rcs_group_mapping g WHERE g.conversation_id={id_expr})
        OR (SELECT COUNT(*) FROM conversation_group_members g WHERE g.conversation_id={id_expr})>=2
        OR EXISTS(SELECT 1 FROM conversation_group_meta g WHERE g.conversation_id={id_expr})
        OR EXISTS(SELECT 1 FROM rcs_link_eligibility_projection e JOIN compaction_frontier f ON f.producer_device_id=e.gateway_device_id AND f.source_sequence=e.producer_sequence AND f.identity=('rcs-link-eligibility:'||e.gateway_device_id||':'||e.conversation_id) WHERE e.conversation_id={id_expr} AND e.eligibility='eligible')
        OR EXISTS(SELECT 1 FROM rcs_conversation_metadata m JOIN compaction_frontier f ON f.producer_device_id=m.producer_device_id AND f.source_sequence=m.source_sequence AND f.identity=('rcs-conversation-metadata:'||m.conversation_id) WHERE m.conversation_id={id_expr})
        OR EXISTS(SELECT 1 FROM metadata k WHERE k.k=('conversation_rcs_reported:'||{id_expr}))
    )")
}

fn valid_retained_rcs_merge_sql(source_expr: &str, target_expr: &str) -> String {
    format!(
        "EXISTS(
            SELECT 1 FROM conversation_counterparts src
            JOIN conversation_counterparts tgt ON tgt.conversation_id = {target_expr}
            WHERE src.conversation_id = {source_expr}
              AND src.counterparts = 1 AND src.carrier_only = 1 AND src.has_group = 0 AND src.message_count > 0
              AND tgt.counterparts = 1 AND tgt.has_group = 0 AND tgt.message_count > 0
              AND src.canonical_address IS NOT NULL AND src.canonical_address LIKE '+%'
              AND src.canonical_address = tgt.canonical_address
              AND NOT {source_excluded} AND {target_synced} AND NOT {target_group}
              AND NOT EXISTS(SELECT 1 FROM conversation_merges parent WHERE parent.source_id = {target_expr})
              AND NOT EXISTS(SELECT 1 FROM conversation_counterpart_messages u WHERE u.conversation_id IN ({source_expr}, {target_expr}) AND u.unresolved = 1)
              AND NOT EXISTS(
                  SELECT 1 FROM conversation_counterparts other
                  WHERE other.canonical_address = tgt.canonical_address
                    AND other.conversation_id <> {target_expr}
                    AND other.counterparts = 1 AND other.has_group = 0 AND other.message_count > 0
                    AND NOT EXISTS(SELECT 1 FROM conversation_merges om WHERE om.source_id = other.conversation_id)
                    AND NOT {other_group} AND ({other_synced} OR {other_local})
              )
        )",
        source_excluded = excluded_carrier_source_for_rcs_target_sql(source_expr),
        target_synced = synced_rcs_one_to_one_sql(target_expr),
        target_group = excluded_group_sql(target_expr),
        other_group = excluded_group_sql("other.conversation_id"),
        other_synced = synced_rcs_one_to_one_sql("other.conversation_id"),
        other_local = local_rcs_hold_sql("other.conversation_id"),
    )
}

fn pending_unmerge(conn: &Connection) -> Result<Option<(String, String)>, Error> {
    if repair_is_complete(conn)? {
        let from_clause = if conversation_match::table_exists(conn, "conversation_unmerge_dirty")? {
            "conversation_unmerge_dirty d CROSS JOIN conversation_merges cm ON cm.source_id = d.source_id"
        } else {
            "conversation_merges cm"
        };
        let excluded = format!(
            "({} OR {})",
            excluded_rcs_or_group_sql("cm.source_id"),
            excluded_rcs_or_group_sql("cm.target_id")
        );
        let kind = merge_kind_sql(conn, "cm.source_id")?;
        let one_to_one = format!("{kind}='one_to_one'");
        let invalid = conn
            .query_row(
                &format!(
                    "SELECT cm.source_id, cm.target_id FROM {from_clause}
                WHERE {excluded} AND {one_to_one} AND NOT {} ORDER BY cm.source_id LIMIT 1",
                    valid_retained_rcs_merge_sql("cm.source_id", "cm.target_id")
                ),
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if invalid.is_some() {
            return Ok(invalid);
        }
        let mut query = conn.prepare(&format!(
            "SELECT DISTINCT tgt.canonical_address FROM {from_clause}
             JOIN conversation_counterparts tgt ON tgt.conversation_id=cm.target_id
             WHERE tgt.canonical_address IS NOT NULL AND {excluded} AND {one_to_one}"
        ))?;
        let addresses = query.query_map([], |row| row.get::<_, String>(0))?;
        for address in addresses {
            let address = address?;
            if !valid_e164(&address) {
                return Ok(conn
                    .query_row(
                        &format!(
                            "SELECT cm.source_id,cm.target_id FROM {from_clause}
                     JOIN conversation_counterparts tgt ON tgt.conversation_id=cm.target_id
                     WHERE tgt.canonical_address=?1 AND {excluded} AND {one_to_one} ORDER BY cm.source_id LIMIT 1"
                        ),
                        [address],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?);
            }
        }
        if conversation_match::table_exists(conn, "conversation_merge_kinds")?
            && conversation_match::table_exists(conn, "conversation_group_rosters")?
        {
            let group_edges: Vec<(String, String, String)> = conn
                .prepare(&format!(
                    "SELECT cm.source_id,cm.target_id,{kind} FROM {from_clause}
                     WHERE {kind} IN ('group_rcs','group_carrier') ORDER BY cm.source_id"
                ))?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<Result<_, _>>()?;
            let generation = group_roster_generation(conn)?;
            for (source, target, edge_kind) in group_edges {
                let source_id = parse(&source)?;
                let target_id = parse(&target)?;
                // Defer revalidation while a roster the edge depends on is still stale.
                if edge_kind == "group_rcs" {
                    if conversation_has_stale_group_rosters(conn, &source, generation)? {
                        continue;
                    }
                } else if conversation_has_stale_group_rosters(conn, &source, generation)?
                    || conversation_has_stale_group_rosters(conn, &target, generation)?
                {
                    continue;
                }
                let retained = source != target
                    && match edge_kind.as_str() {
                        "group_rcs" => match eligible_carrier_group_core(conn, source_id, true)? {
                            Some(key) => eligible_group_rcs_target(conn, target_id, &key, true)?,
                            None => false,
                        },
                        _ => {
                            let target_merged: bool = conn.query_row(
                                "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?1)",
                                [&target],
                                |row| row.get(0),
                            )?;
                            !target_merged
                                && match (
                                    eligible_carrier_group_core(conn, source_id, false)?,
                                    eligible_carrier_group_core(conn, target_id, false)?,
                                ) {
                                    (Some(source_key), Some(target_key)) => {
                                        source_key == target_key
                                    }
                                    _ => false,
                                }
                        }
                    };
                if !retained {
                    return Ok(Some((source, target)));
                }
            }
        }
        return Ok(None);
    }
    const PRE_REPAIR_DEFERRAL_SQL: &str = " AND NOT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection e WHERE e.conversation_id IN (conversation_merges.source_id, conversation_merges.target_id) AND NOT EXISTS(SELECT 1 FROM compaction_frontier f WHERE f.producer_device_id=e.gateway_device_id AND f.source_sequence=e.producer_sequence AND f.identity=('rcs-link-eligibility:'||e.gateway_device_id||':'||e.conversation_id)))
          AND NOT EXISTS(SELECT 1 FROM rcs_conversation_metadata r WHERE r.conversation_id IN (conversation_merges.source_id, conversation_merges.target_id) AND NOT EXISTS(SELECT 1 FROM compaction_frontier f WHERE f.producer_device_id=r.producer_device_id AND f.source_sequence=r.source_sequence AND f.identity=('rcs-conversation-metadata:'||r.conversation_id)))";
    Ok(conn.query_row(
        &format!("SELECT source_id,target_id FROM conversation_merges WHERE ({} OR {}){PRE_REPAIR_DEFERRAL_SQL} ORDER BY source_id LIMIT 1",
            pre_repair_unmerge_excluded_sql("source_id"), pre_repair_unmerge_excluded_sql("target_id")),
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?)
}

fn begin_unmerge(conn: &mut Connection, source: &str, target: &str) -> Result<(), Error> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let source_id = parse(source)?;
    let kind = edge_kind(&tx, source)?;
    tx.execute(
        "DELETE FROM conversation_merges WHERE source_id=?1",
        [source],
    )?;
    crate::duplicate_suppression::clear_for_source(&tx, source)?;
    tx.execute(
        "DELETE FROM conversation_merge_kinds WHERE source_id=?1",
        [source],
    )?;
    tx.execute(
        "DELETE FROM conversation_merge_job_members WHERE source_id=?1 OR member_id=?1",
        [source],
    )?;
    tx.execute("INSERT INTO conversation_merge_jobs(source_id,target_id,cursor,state,member_id) VALUES(?1,?2,0,'reverting','') ON CONFLICT(source_id) DO UPDATE SET target_id=excluded.target_id,cursor=0,state='reverting',member_id=''", params![source, target])?;
    tx.execute(
        "INSERT INTO conversation_merge_job_kinds(source_id,kind) VALUES(?1,?2) ON CONFLICT(source_id) DO UPDATE SET kind=excluded.kind",
        params![source, kind.code()],
    )?;
    let excluded: bool = tx.query_row(
        &format!("SELECT {}", excluded_rcs_or_group_sql("?1")),
        [source],
        |r| r.get(0),
    )?;
    let (target_is_rcs, source_has_local_hold, target_has_local_hold): (bool, bool, bool) = tx
        .query_row(
            &format!(
                "SELECT ({} OR {}), {}, {}",
                synced_rcs_one_to_one_sql("?2"),
                local_rcs_hold_sql("?2"),
                local_rcs_hold_sql("?1"),
                local_rcs_hold_sql("?2")
            ),
            params![source, target],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
    if kind != MergeKind::OneToOne {
        tx.execute(
            "UPDATE mms_thread_conversations SET conversation_id=?1
             WHERE conversation_id=?2 AND EXISTS(
               SELECT 1 FROM conversation_merge_moved_threads t
               WHERE t.source_id=?3
                 AND t.source_device_id=mms_thread_conversations.source_device_id
                 AND t.source_generation=mms_thread_conversations.source_generation
                 AND t.subscription_id=mms_thread_conversations.subscription_id
                 AND t.provider_thread_id=mms_thread_conversations.provider_thread_id
             )",
            params![source, target, source],
        )?;
        tx.execute(
            "DELETE FROM conversation_merge_moved_threads WHERE source_id=?1",
            [source],
        )?;
    } else if excluded
        && !crate::rcs_group::is_group_conversation(&tx, source_id)?
        && (!target_is_rcs || (source_has_local_hold && !target_has_local_hold))
    {
        let canonical: Option<String> = tx
            .query_row(
                "SELECT canonical_address FROM conversation_counterparts WHERE conversation_id=?1",
                [source],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(canonical) = canonical {
            let region = conversation_match::identity_region(&tx)?;
            let addresses: Vec<String> = tx
                .prepare("SELECT address FROM addresses WHERE conversation_id=?1")?
                .query_map([target], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for address in addresses {
                if address == canonical
                    || conversation_match::canonical_address(&address, Some(&region)) == canonical
                {
                    tx.execute("UPDATE addresses SET conversation_id=?1 WHERE address=?2 AND conversation_id=?3", params![source, address, target])?;
                }
            }
        }
    }
    tx.execute("UPDATE banner_candidates SET conversation_id=?1 WHERE kind='message' AND conversation_id=?2 AND EXISTS(SELECT 1 FROM messages m WHERE m.id=banner_candidates.id AND m.conversation_id=?1)", params![source, target])?;
    let gateways: Vec<String> = tx.prepare("SELECT gateway_device_id FROM rcs_link_eligibility_projection WHERE conversation_id=?1 AND eligibility='eligible'")?
        .query_map([source], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for gateway in gateways {
        crate::reactions::settle_staged_message_reactions(&tx, source_id, parse(&gateway)?)?;
    }
    crate::set_meta(&tx, "conversation_merge_dirty", "1")?;
    crate::duplicate_suppression::enqueue_dirty(&tx, target)?;
    crate::duplicate_suppression::enqueue_dirty(&tx, source)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn threads_cannot_converge_to_command(
    conn: &Connection,
    command_conversation: ConversationId,
    indexed_conversation: ConversationId,
) -> Result<bool, Error> {
    if command_conversation == indexed_conversation {
        return Ok(false);
    }
    let command = command_conversation.to_string();
    let indexed = indexed_conversation.to_string();
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merge_jobs WHERE source_id IN (?1,?2) OR target_id IN (?1,?2))
        OR EXISTS(SELECT 1 FROM messages WHERE conversation_id IN (?1,?2) AND local_order>COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_counterpart_cursor'),0))
        OR EXISTS(SELECT 1 FROM conversation_counterpart_messages WHERE conversation_id IN (?1,?2) AND unresolved=1 AND generation<COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_mms_generation'),0))",
        params![command, indexed], |r| r.get(0))?;
    if pending {
        return Ok(false);
    }
    let merged: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?1) OR EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?2 AND target_id<>?1)",
        params![command, indexed],
        |r| r.get(0),
    )?;
    if merged {
        return Ok(true);
    }
    let Some(address) = canonical_address_of(conn, command_conversation)? else {
        return Ok(true);
    };
    if canonical_address_of(conn, indexed_conversation)?.as_deref() != Some(&address) {
        return Ok(true);
    }
    let can_converge = (command < indexed
        && eligible(conn, command_conversation)?
        && eligible(conn, indexed_conversation)?)
        || (eligible_rcs_target(conn, command_conversation)?
            && eligible_carrier_for_rcs_target(conn, indexed_conversation)?
            && unique_rcs_target_for_address(conn, &address)? == Some(command_conversation));
    Ok(!can_converge)
}

pub(crate) fn converge(conn: &mut Connection, budget: usize) -> Result<bool, Error> {
    repair_rcs_merges(conn)?;
    for _ in 0..budget {
        let clear_dirty_unmerge = repair_is_complete(conn)?
            && conversation_match::table_exists(conn, "conversation_unmerge_dirty")?;
        if let Some((source, target)) = pending_unmerge(conn)? {
            begin_unmerge(conn, &source, &target)?;
            continue;
        }
        if clear_dirty_unmerge
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_unmerge_dirty)",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            conn.execute("DELETE FROM conversation_unmerge_dirty", [])?;
        }
        if merge_step(conn)? {
            continue;
        }
        if crate::get_meta(conn, "conversation_merge_dirty")?.as_deref() != Some("0") {
            if let Some((target, source, kind)) = candidate_pair_with_kind(conn)? {
                let tx =
                    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
                    params![source.to_string(), target.to_string()],
                )?;
                if inserted != 0 {
                    tx.execute(
                        "INSERT INTO conversation_merge_job_kinds(source_id,kind) VALUES(?1,?2) ON CONFLICT(source_id) DO UPDATE SET kind=excluded.kind",
                        params![source.to_string(), kind.code()],
                    )?;
                }
                tx.commit()?;
                continue;
            }
            crate::set_meta(conn, "conversation_merge_dirty", "0")?;
        }
        if drain_dirty_target_rosters(conn)?
            || resummarize_stale_group_rosters(conn)?
            || group_roster_backfill_step(conn)?
        {
            continue;
        }
        if resummarize_unresolved(conn)? {
            continue;
        }
        if !backfill_step(conn)? {
            if crate::duplicate_suppression::reconcile_dirty(conn, 1)? {
                continue;
            }
            if candidate_pair_with_kind(conn)?.is_some() {
                crate::set_meta(conn, "conversation_merge_dirty", "1")?;
                continue;
            }
            return Ok(false);
        }
    }
    has_work(conn)
}

pub(crate) fn has_work(conn: &Connection) -> Result<bool, Error> {
    let pending = backfill_pending(conn)?;
    let jobs: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merge_jobs)",
        [],
        |row| row.get(0),
    )?;
    let unresolved: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_counterpart_messages WHERE unresolved=1 AND generation<COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_mms_generation'),0))",
        [], |row| row.get(0),
    )?;
    // Revalidated edges are drained by `converge`, so later checks do not revalidate them again.
    let dirty_unmerge = repair_is_complete(conn)?
        && conversation_match::table_exists(conn, "conversation_unmerge_dirty")?
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_unmerge_dirty)",
            [],
            |row| row.get(0),
        )?;
    Ok(pending
        || jobs
        || unresolved
        || dirty_unmerge
        || dirty_target_rosters_pending(conn)?
        || group_roster_backfill_pending(conn)?
        || stale_group_rosters_pending(conn)?
        || pending_unmerge(conn)?.is_some()
        || candidate_pair_with_kind(conn)?.is_some()
        || crate::duplicate_suppression::has_work(conn)?)
}

pub(crate) fn survivor(conn: &Connection, id: ConversationId) -> Result<ConversationId, Error> {
    let target: Option<String> = conn
        .query_row(
            "SELECT target_id FROM conversation_merges WHERE source_id=?",
            [id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    target
        .map(|target| parse(&target))
        .transpose()
        .map(|v| v.unwrap_or(id))
}

/// Resolves `id` to its merge survivor when the `conversation_merges` table exists, returning `id`
/// unchanged otherwise. Carrier-only proof record, admission, and invalidation all consult this so
/// a queued command that retains a merged-away conversation id reads and writes the survivor's key.
pub(crate) fn survivor_or_self(
    conn: &Connection,
    id: ConversationId,
) -> Result<ConversationId, Error> {
    if conversation_match::table_exists(conn, "conversation_merges")? {
        survivor(conn, id)
    } else {
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survivor_reads_flattened_mapping_and_preserves_unmerged_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_merges(source_id TEXT PRIMARY KEY, target_id TEXT NOT NULL)",
        )
        .unwrap();
        let source = ConversationId::new();
        let target = ConversationId::new();
        assert_eq!(survivor(&conn, source).unwrap(), source);
        conn.execute(
            "INSERT INTO conversation_merges VALUES(?,?)",
            [source.to_string(), target.to_string()],
        )
        .unwrap();
        assert_eq!(survivor(&conn, source).unwrap(), target);
    }

    #[test]
    fn backfill_resumes_and_quarantines_undecodable_summaries() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("backfill.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        for index in 0..(BACKFILL_ROWS + 1) {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                params![format!("message-{index}"), format!("conversation-{index}"), "device", index, "{}"],
            ).unwrap();
        }
        assert!(converge(&mut store.conn, 1).unwrap());
        let count: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM conversation_counterparts WHERE carrier_only=0 AND has_group=1",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, BACKFILL_ROWS);
        assert!(!converge(&mut store.conn, 1).unwrap());
        let count: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM conversation_counterparts WHERE carrier_only=0 AND has_group=1",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, BACKFILL_ROWS + 1);
    }

    #[test]
    fn unique_synced_rcs_target_is_candidate_regardless_of_uuid_order() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("rcs-candidate.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let mut ids = [ConversationId::new(), ConversationId::new()];
        ids.sort_by_key(ToString::to_string);
        for id in ids {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                    [id.to_string()],
                )
                .unwrap();
        }
        crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
        for (target, source) in [(ids[0], ids[1]), (ids[1], ids[0])] {
            mark_rcs_reported(&store.conn, target).unwrap();
            assert_eq!(candidate_pair(&store.conn).unwrap(), Some((target, source)));
            store
                .conn
                .execute(
                    "DELETE FROM metadata WHERE k=?",
                    [format!("conversation_rcs_reported:{target}")],
                )
                .unwrap();
        }
    }

    #[test]
    fn rcs_target_keeps_clean_child_when_reported_sibling_unmerges() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("rcs-children.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let target = ConversationId::new();
        let children = [ConversationId::new(), ConversationId::new()];
        for (index, id) in [target, children[0], children[1]].iter().enumerate() {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',?,'{}',0)",
                params![format!("child-{index}"), id.to_string(), index as i64],
            ).unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
        mark_rcs_reported(&store.conn, target).unwrap();
        for source in children {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
                    params![source.to_string(), target.to_string()],
                )
                .unwrap();
            while merge_step(&mut store.conn).unwrap() {}
        }
        assert_eq!(pending_unmerge(&store.conn).unwrap(), None);
        mark_rcs_reported(&store.conn, children[1]).unwrap();
        let (source, destination) = pending_unmerge(&store.conn).unwrap().unwrap();
        assert_eq!(source, children[1].to_string());
        begin_unmerge(&mut store.conn, &source, &destination).unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        assert_eq!(survivor(&store.conn, children[0]).unwrap(), target);
        assert_eq!(survivor(&store.conn, children[1]).unwrap(), children[1]);
        assert_eq!(
            pending_unmerge(&store.conn).unwrap(),
            Some((children[0].to_string(), target.to_string()))
        );
    }

    #[test]
    fn rcs_target_keeps_clean_child_when_group_sibling_unmerges() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("group-child.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let target = ConversationId::new();
        let children = [ConversationId::new(), ConversationId::new()];
        for (index, id) in [target, children[0], children[1]].iter().enumerate() {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',?,'{}',0)",
                params![format!("group-child-{index}"), id.to_string(), index as i64],
            ).unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        crate::set_meta(&store.conn, "conversation_counterpart_cursor", "999").unwrap();
        crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
        mark_rcs_reported(&store.conn, target).unwrap();
        for source in children {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
                    params![source.to_string(), target.to_string()],
                )
                .unwrap();
            while merge_step(&mut store.conn).unwrap() {}
        }
        store
            .conn
            .execute(
                "UPDATE conversation_counterparts SET has_group=1 WHERE conversation_id=?",
                [children[1].to_string()],
            )
            .unwrap();
        let (source, destination) = pending_unmerge(&store.conn).unwrap().unwrap();
        assert_eq!(source, children[1].to_string());
        begin_unmerge(&mut store.conn, &source, &destination).unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        assert_eq!(survivor(&store.conn, children[0]).unwrap(), target);
        assert_eq!(survivor(&store.conn, children[1]).unwrap(), children[1]);
        assert!(!converge(&mut store.conn, 16).unwrap());
    }

    #[test]
    fn second_rcs_thread_produces_same_layout_regardless_of_convergence_order() {
        for carrier_count in [1, 2] {
            let mut carriers = [ConversationId::new(), ConversationId::new()];
            carriers.sort_by_key(ToString::to_string);
            let targets = [ConversationId::new(), ConversationId::new()];
            let mut layouts = Vec::new();
            for late_target in [true, false] {
                let directory = tempfile::TempDir::new().unwrap();
                let client = crate::Client::open(
                    crate::ClientConfig {
                        database_path: directory.path().join("order.db"),
                        vault_id: crate::VaultId::new(),
                        device_id: crate::DeviceId::new(),
                    },
                    crate::DatabaseKey::new(&[3; 32]).unwrap(),
                )
                .unwrap();
                let mut store = client.lock().unwrap();
                let insert = |id: ConversationId| {
                    let id = id.to_string();
                    store.conn.execute(
                        "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',1,'{}',0)",
                        params![id, id],
                    ).unwrap();
                    store
                        .conn
                        .execute(
                            "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                            params![id, "+14155552671"],
                        )
                        .unwrap();
                    store.conn.execute(
                        "INSERT INTO conversation_message_counts VALUES(?,1,1) ON CONFLICT(conversation_id) DO UPDATE SET total=1,processed=1",
                        [id],
                    ).unwrap();
                };
                for id in carriers.iter().take(carrier_count).chain(&targets[..1]) {
                    insert(*id);
                }
                if !late_target {
                    insert(targets[1]);
                }
                crate::set_meta(&store.conn, "conversation_counterpart_cursor", "999").unwrap();
                crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
                mark_rcs_reported(&store.conn, targets[0]).unwrap();
                if !late_target {
                    mark_rcs_reported(&store.conn, targets[1]).unwrap();
                }
                if late_target {
                    assert!(!converge(&mut store.conn, 100).unwrap());
                    for carrier in carriers.iter().take(carrier_count) {
                        assert_eq!(survivor(&store.conn, *carrier).unwrap(), targets[0]);
                    }
                    let id = targets[1].to_string();
                    store.conn.execute(
                        "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',1,'{}',0)",
                        params![id, id],
                    ).unwrap();
                    store
                        .conn
                        .execute(
                            "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                            params![id, "+14155552671"],
                        )
                        .unwrap();
                    store.conn.execute(
                        "INSERT INTO conversation_message_counts VALUES(?,1,1) ON CONFLICT(conversation_id) DO UPDATE SET total=1,processed=1",
                        [id],
                    ).unwrap();
                    mark_rcs_reported(&store.conn, targets[1]).unwrap();
                    assert!(has_work(&store.conn).unwrap());
                }
                assert!(!converge(&mut store.conn, 100).unwrap());
                assert!(!has_work(&store.conn).unwrap());
                let ids = carriers[..carrier_count].iter().chain(&targets);
                layouts.push(
                    ids.map(|id| survivor(&store.conn, *id).unwrap())
                        .collect::<Vec<_>>(),
                );
            }
            let mut expected = vec![carriers[0]; carrier_count];
            expected.extend(targets);
            assert_eq!(layouts, vec![expected.clone(), expected]);
        }
    }

    #[test]
    fn converge_drains_dirty_unmerge_edges_and_only_revalidates_mutated_contact() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("dirty-edges.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let mut pairs = Vec::new();
        for index in 0..10 {
            let address = format!("+14155552{:03}", 600 + index);
            let carrier = ConversationId::new();
            let target = ConversationId::new();
            for id in [carrier, target] {
                let id = id.to_string();
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',1,'{}',0)",
                    params![id, id],
                ).unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                        params![id, address],
                    )
                    .unwrap();
                store.conn.execute(
                    "INSERT INTO conversation_message_counts VALUES(?,1,1) ON CONFLICT(conversation_id) DO UPDATE SET total=1,processed=1",
                    [id],
                ).unwrap();
            }
            mark_rcs_reported(&store.conn, target).unwrap();
            pairs.push((carrier, target, address));
        }
        crate::set_meta(&store.conn, "conversation_counterpart_cursor", "999").unwrap();
        crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
        assert!(!converge(&mut store.conn, 1000).unwrap());
        assert!(!has_work(&store.conn).unwrap());
        let dirty_count = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM conversation_unmerge_dirty",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(dirty_count(&store.conn), 0);
        for (carrier, target, _) in &pairs {
            assert_eq!(survivor(&store.conn, *carrier).unwrap(), *target);
        }
        // A touched edge that is still valid is drained without undoing its merge.
        store
            .conn
            .execute(
                "UPDATE conversation_counterparts SET message_count=2 WHERE conversation_id=?",
                [pairs[5].1.to_string()],
            )
            .unwrap();
        assert_eq!(dirty_count(&store.conn), 1);
        assert!(pending_unmerge(&store.conn).unwrap().is_none());
        assert!(has_work(&store.conn).unwrap());
        assert!(!converge(&mut store.conn, 1000).unwrap());
        assert_eq!(dirty_count(&store.conn), 0);
        assert!(!has_work(&store.conn).unwrap());
        let competing = ConversationId::new();
        let id = competing.to_string();
        store.conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',1,'{}',0)",
            params![id, id],
        ).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                params![id, pairs[3].2],
            )
            .unwrap();
        store.conn.execute(
            "INSERT INTO conversation_message_counts VALUES(?,1,1) ON CONFLICT(conversation_id) DO UPDATE SET total=1,processed=1",
            [id],
        ).unwrap();
        mark_rcs_reported(&store.conn, competing).unwrap();
        // An outer UPSERT must not override the dirty trigger's conflict handling.
        store
            .conn
            .execute(
                "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)
             ON CONFLICT(conversation_id) DO UPDATE SET message_count=excluded.message_count",
                params![competing.to_string(), pairs[3].2],
            )
            .unwrap();
        let dirty: Vec<String> = store
            .conn
            .prepare("SELECT source_id FROM conversation_unmerge_dirty")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(dirty, vec![pairs[3].0.to_string()]);
        assert!(has_work(&store.conn).unwrap());
        assert!(!converge(&mut store.conn, 1000).unwrap());
        assert_eq!(dirty_count(&store.conn), 0);
        for (index, (carrier, target, _)) in pairs.iter().enumerate() {
            assert_eq!(
                survivor(&store.conn, *carrier).unwrap(),
                if index == 3 { *carrier } else { *target }
            );
        }
    }

    #[test]
    fn two_rcs_targets_leave_carriers_to_converge_with_each_other() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("rcs-ambiguous.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let mut ids = [
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
        ];
        ids.sort_by_key(ToString::to_string);
        for id in ids {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                    [id.to_string()],
                )
                .unwrap();
        }
        crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
        mark_rcs_reported(&store.conn, ids[1]).unwrap();
        assert!(!threads_cannot_converge_to_command(&store.conn, ids[1], ids[0]).unwrap());
        assert!(!threads_cannot_converge_to_command(&store.conn, ids[1], ids[2]).unwrap());
        mark_rcs_reported(&store.conn, ids[3]).unwrap();
        assert_eq!(candidate_pair(&store.conn).unwrap(), Some((ids[0], ids[2])));
        assert!(threads_cannot_converge_to_command(&store.conn, ids[1], ids[3]).unwrap());
        assert!(threads_cannot_converge_to_command(&store.conn, ids[1], ids[0]).unwrap());
    }

    #[test]
    fn unique_synced_rcs_target_absorbs_carrier_siblings_regardless_of_uuid_order() {
        for target_is_first in [false, true] {
            let directory = tempfile::TempDir::new().unwrap();
            let client = crate::Client::open(
                crate::ClientConfig {
                    database_path: directory.path().join("rcs-converge.db"),
                    vault_id: crate::VaultId::new(),
                    device_id: crate::DeviceId::new(),
                },
                crate::DatabaseKey::new(&[3; 32]).unwrap(),
            )
            .unwrap();
            let mut store = client.lock().unwrap();
            let mut ids = [ConversationId::new(), ConversationId::new()];
            ids.sort_by_key(ToString::to_string);
            let (target, source) = if target_is_first {
                (ids[0], ids[1])
            } else {
                (ids[1], ids[0])
            };
            for (index, id) in ids.iter().enumerate() {
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?, 'device',?,'{}',0)",
                    params![format!("message-{index}"), id.to_string(), index as i64],
                ).unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                        params![id.to_string(), "+14155552671"],
                    )
                    .unwrap();
                store.conn.execute(
                    "INSERT INTO conversation_message_counts VALUES(?,1,1) ON CONFLICT(conversation_id) DO UPDATE SET total=1,processed=1",
                    [id.to_string()],
                ).unwrap();
            }
            store.conn.execute(
                "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('capture',?,'capture','message',1)",
                [source.to_string()],
            ).unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO addresses(address,conversation_id) VALUES('+14155552671',?)",
                    [source.to_string()],
                )
                .unwrap();
            store.conn.execute(
                "INSERT INTO mms_thread_conversations VALUES('device','generation','sim','thread',?)",
                [source.to_string()],
            ).unwrap();
            crate::set_meta(&store.conn, "conversation_counterpart_cursor", "999").unwrap();
            crate::set_meta(&store.conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
            mark_rcs_reported(&store.conn, target).unwrap();
            assert!(!converge(&mut store.conn, 100).unwrap());
            assert_eq!(survivor(&store.conn, source).unwrap(), target);
            for table in ["addresses", "mms_thread_conversations"] {
                let actual: String = store
                    .conn
                    .query_row(&format!("SELECT conversation_id FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(actual, target.to_string());
            }
            assert_eq!(pending_unmerge(&store.conn).unwrap(), None);
            assert!(!has_work(&store.conn).unwrap());
        }
    }

    #[test]
    fn eligibility_requires_one_valid_carrier_counterpart() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("eligibility.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let id = ConversationId::new();
        store
            .conn
            .execute(
                "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                params![id.to_string(), "+14155552671"],
            )
            .unwrap();
        assert!(eligible(&store.conn, id).unwrap());
        store.conn.execute(
            "UPDATE conversation_counterparts SET canonical_address='123' WHERE conversation_id=?",
            [id.to_string()],
        ).unwrap();
        assert!(!eligible(&store.conn, id).unwrap());
        store.conn.execute(
            "UPDATE conversation_counterparts SET canonical_address='+14155552671',counterparts=2 WHERE conversation_id=?",
            [id.to_string()],
        ).unwrap();
        assert!(!eligible(&store.conn, id).unwrap());
        store
            .conn
            .execute(
                "UPDATE conversation_counterparts SET counterparts=1 WHERE conversation_id=?",
                [id.to_string()],
            )
            .unwrap();
        store.conn.execute(
            "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'link','message',1)",
            [id.to_string()],
        ).unwrap();
        assert!(!eligible(&store.conn, id).unwrap());
        store
            .conn
            .execute(
                "DELETE FROM rcs_mirror_ids WHERE conversation_id=?",
                [id.to_string()],
            )
            .unwrap();
        for address in ["+14155552671", "+14155552672"] {
            store.conn.execute(
                "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                params![id.to_string(), address],
            ).unwrap();
        }
        assert!(!eligible(&store.conn, id).unwrap());
        assert!(!eligible(&store.conn, ConversationId::new()).unwrap());
    }

    #[test]
    fn candidate_pair_agrees_with_eligibility_and_ignores_invalid_numbers() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: dir.path().join("pairs.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let mut ids = [ConversationId::new(), ConversationId::new()];
        ids.sort_by_key(ToString::to_string);
        for id in ids {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                    [id.to_string()],
                )
                .unwrap();
        }
        let (a, b) = candidate_pair(&store.conn).unwrap().unwrap();
        assert!(eligible(&store.conn, a).unwrap() && eligible(&store.conn, b).unwrap());
        assert!(!threads_cannot_converge_to_command(&store.conn, ids[0], ids[1]).unwrap());
        assert!(threads_cannot_converge_to_command(&store.conn, ids[1], ids[0]).unwrap());
        store
            .conn
            .execute(
                "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
                params![ids[1].to_string(), ids[0].to_string()],
            )
            .unwrap();
        assert!(!threads_cannot_converge_to_command(&store.conn, ids[1], ids[0]).unwrap());
        store
            .conn
            .execute("DELETE FROM conversation_merge_jobs", [])
            .unwrap();
        store.conn.execute("INSERT INTO conversation_counterpart_messages(message_id,conversation_id,unresolved) VALUES('unresolved',?,1)", [ids[1].to_string()]).unwrap();
        assert_eq!(candidate_pair(&store.conn).unwrap(), None);
        store
            .conn
            .execute(
                "DELETE FROM conversation_counterpart_messages WHERE message_id='unresolved'",
                [],
            )
            .unwrap();
        store.conn.execute("INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES('failed',?,'device',1,'{}',0)", [ids[1].to_string()]).unwrap();
        store
            .conn
            .execute("INSERT INTO rcs_message_status VALUES('failed',3,0)", [])
            .unwrap();
        assert!(eligible(&store.conn, ids[1]).unwrap());
        mark_rcs_reported(&store.conn, ids[1]).unwrap();
        assert!(!eligible(&store.conn, ids[1]).unwrap());
        store
            .conn
            .execute(
                "DELETE FROM metadata WHERE k=?",
                [format!("conversation_rcs_reported:{}", ids[1])],
            )
            .unwrap();
        crate::set_meta(&store.conn, "conversation_counterpart_cursor", "999").unwrap();
        store
            .conn
            .execute(
                "UPDATE conversation_counterparts SET canonical_address='+123'",
                [],
            )
            .unwrap();
        assert_eq!(candidate_pair(&store.conn).unwrap(), None);
        assert!(!threads_cannot_converge_to_command(&store.conn, ids[0], ids[0]).unwrap());
        assert!(threads_cannot_converge_to_command(&store.conn, ids[0], ids[1]).unwrap());
    }

    #[test]
    fn reported_child_unmerges_without_disturbing_carrier_sibling() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: dir.path().join("unmerge.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let mut ids = [
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
        ];
        ids.sort_by_key(ToString::to_string);
        for (i, id) in ids.iter().enumerate() {
            store.conn.execute("INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)", params![format!("message-{i}"),id.to_string(),"device",i as i64,"{}"]).unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO addresses(address,conversation_id) VALUES('+14155552671',?)",
                [ids[2].to_string()],
            )
            .unwrap();
        store.conn.execute("INSERT INTO banner_candidates(id,kind,conversation_id,title,body,created_at) VALUES('message-2','message',?,'title','body',1)", [ids[2].to_string()]).unwrap();
        for source in [ids[1], ids[2]] {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
                    params![source.to_string(), ids[0].to_string()],
                )
                .unwrap();
            while merge_step(&mut store.conn).unwrap() {}
        }
        mark_rcs_reported(&store.conn, ids[2]).unwrap();
        let (source, target) = pending_unmerge(&store.conn).unwrap().unwrap();
        assert_eq!(
            (source.as_str(), target.as_str()),
            (ids[2].to_string().as_str(), ids[0].to_string().as_str())
        );
        begin_unmerge(&mut store.conn, &source, &target).unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        assert_eq!(survivor(&store.conn, ids[1]).unwrap(), ids[0]);
        assert_eq!(survivor(&store.conn, ids[2]).unwrap(), ids[2]);
        for (sql, key) in [
            (
                "SELECT conversation_id FROM addresses WHERE address='+14155552671'",
                "address",
            ),
            (
                "SELECT conversation_id FROM banner_candidates WHERE id='message-2'",
                "banner",
            ),
            (
                "SELECT effective_conversation_id FROM messages WHERE id='message-2'",
                "message",
            ),
        ] {
            let actual: String = store.conn.query_row(sql, [], |r| r.get(0)).unwrap();
            assert_eq!(actual, ids[2].to_string(), "{key}");
        }
    }

    #[test]
    fn quiescent_repair_preserves_clean_dirty_flag_before_backfill() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: dir.path().join("quiet.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        crate::set_meta(conn, "compaction_backfill_complete", "0").unwrap();
        crate::set_meta(conn, "conversation_merge_dirty", "0").unwrap();
        repair_rcs_merges(conn).unwrap();
        assert_eq!(
            crate::get_meta(conn, "conversation_merge_dirty")
                .unwrap()
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn repair_preserves_chained_projection_rows_in_both_revision_orders() {
        for (low_rev, mid_rev) in [(1, 2), (2, 1)] {
            let dir = tempfile::TempDir::new().unwrap();
            let client = crate::Client::open(
                crate::ClientConfig {
                    database_path: dir.path().join("chain.db"),
                    vault_id: crate::VaultId::new(),
                    device_id: crate::DeviceId::new(),
                },
                crate::DatabaseKey::new(&[3; 32]).unwrap(),
            )
            .unwrap();
            let store = client.lock().unwrap();
            let conn = &store.conn;
            let mut ids = [
                ConversationId::new(),
                ConversationId::new(),
                ConversationId::new(),
            ];
            ids.sort_by_key(|id| id.to_string());
            let [low, mid, high] = ids;
            let gateway = crate::DeviceId::new();
            for (source, target) in [(high, mid), (mid, low)] {
                conn.execute(
                    "INSERT INTO conversation_merges VALUES(?,?)",
                    params![source.to_string(), target.to_string()],
                )
                .unwrap();
            }
            for (old, original, revision, link_seq, metadata_seq) in
                [(low, mid, low_rev, 1, 3), (mid, high, mid_rev, 2, 4)]
            {
                conn.execute(
                    "INSERT INTO rcs_link_eligibility_projection VALUES(?,?,'eligible',1,?,3,?)",
                    params![gateway.to_string(), old.to_string(), revision, link_seq],
                )
                .unwrap();
                let encryption: Option<i64> = (old != low).then_some(1);
                conn.execute(
                    "INSERT INTO rcs_conversation_metadata VALUES(?,'rcs',?,0,?,?,?,?)",
                    params![
                        old.to_string(),
                        encryption,
                        revision,
                        gateway.to_string(),
                        gateway.to_string(),
                        metadata_seq
                    ],
                )
                .unwrap();
                for (sequence, identity) in [
                    (
                        link_seq,
                        format!("rcs-link-eligibility:{gateway}:{original}"),
                    ),
                    (
                        metadata_seq,
                        format!("rcs-conversation-metadata:{original}"),
                    ),
                ] {
                    conn.execute("INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)", params![gateway.to_string(), sequence, identity]).unwrap();
                }
            }
            let unmerged = ConversationId::new();
            conn.execute(
                "INSERT INTO rcs_link_eligibility_projection VALUES(?,?,'eligible',1,9,3,1)",
                params![gateway.to_string(), unmerged.to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO rcs_conversation_metadata VALUES(?,'rcs',1,0,9,?,?,3)",
                params![
                    unmerged.to_string(),
                    gateway.to_string(),
                    gateway.to_string()
                ],
            )
            .unwrap();
            crate::set_meta(conn, "compaction_backfill_complete", "0").unwrap();
            repair_rcs_merges(conn).unwrap();
            for (id, revision, encryption) in [
                (mid, low_rev, None),
                (high, mid_rev, Some(1)),
                (unmerged, 9, Some(1)),
            ] {
                let link: i64 = conn.query_row("SELECT mapping_revision FROM rcs_link_eligibility_projection WHERE gateway_device_id=? AND conversation_id=?", params![gateway.to_string(), id.to_string()], |r| r.get(0)).unwrap();
                let (metadata, recovered_encryption): (i64, Option<i64>) = conn.query_row("SELECT logical_revision,rcs_encryption FROM rcs_conversation_metadata WHERE conversation_id=?", [id.to_string()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                assert_eq!((link, metadata), (revision, revision));
                assert_eq!(recovered_encryption, encryption);
            }
        }
    }

    #[test]
    fn repair_restores_frontier_provenance_and_waits_for_backfill() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: dir.path().join("repair.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let conn = &store.conn;
        let source = ConversationId::new();
        let target = ConversationId::new();
        let gateway = crate::DeviceId::new();
        conn.execute(
            "INSERT INTO conversation_merges VALUES(?,?)",
            params![source.to_string(), target.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_link_eligibility_projection VALUES(?,?,'eligible',1,2,3,4)",
            params![gateway.to_string(), target.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_conversation_metadata VALUES(?,'rcs',1,0,2,?,?,5)",
            params![target.to_string(), gateway.to_string(), gateway.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)",
            params![
                gateway.to_string(),
                4,
                format!("rcs-link-eligibility:{gateway}:{source}")
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)",
            params![
                gateway.to_string(),
                5,
                format!("rcs-conversation-metadata:{source}")
            ],
        )
        .unwrap();
        crate::set_meta(conn, "compaction_backfill_complete", "0").unwrap();
        repair_rcs_merges(conn).unwrap();
        assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=? AND eligibility='eligible')", [source.to_string()], |r| r.get::<_, bool>(0)).unwrap());
        assert!(
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?)",
                [source.to_string()],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        assert!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
        assert_eq!(
            crate::get_meta(conn, &format!("conversation_rcs_reported:{source}"))
                .unwrap()
                .as_deref(),
            Some("1")
        );
        assert_ne!(
            crate::get_meta(conn, "conversation_merge_rcs_repair_v1")
                .unwrap()
                .as_deref(),
            Some("1")
        );
        let other_gateway = crate::DeviceId::new();
        conn.execute(
            "INSERT INTO rcs_link_eligibility_projection VALUES(?,?,'eligible',1,1,1,22)",
            params![other_gateway.to_string(), target.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)",
            params![
                other_gateway.to_string(),
                23,
                format!("rcs-link-eligibility:{other_gateway}:{source}")
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_conversation_metadata VALUES(?,'rcs',1,0,1,?,?,24)",
            params![
                target.to_string(),
                other_gateway.to_string(),
                other_gateway.to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)",
            params![
                other_gateway.to_string(),
                25,
                format!("rcs-conversation-metadata:{source}")
            ],
        )
        .unwrap();
        mark_rcs_reported(conn, target).unwrap();
        repair_rcs_merges(conn).unwrap();
        assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
        assert!(
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?)",
                [target.to_string()],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        crate::set_meta(conn, "compaction_backfill_complete", "1").unwrap();
        conn.execute(
            "INSERT INTO compaction_backfill_skipped VALUES('journal',1,1)",
            [],
        )
        .unwrap();
        repair_rcs_merges(conn).unwrap();
        assert_ne!(
            crate::get_meta(conn, "conversation_merge_rcs_repair_v1")
                .unwrap()
                .as_deref(),
            Some("1")
        );
        conn.execute("DELETE FROM compaction_backfill_skipped", [])
            .unwrap();
        repair_rcs_merges(conn).unwrap();
        assert!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
        assert!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
        assert_eq!(
            crate::get_meta(conn, &format!("conversation_rcs_reported:{target}")).unwrap(),
            None
        );
        assert_eq!(
            crate::get_meta(conn, "conversation_merge_rcs_repair_v1")
                .unwrap()
                .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn confirmed_rcs_unmerge_waits_for_unproven_participant_projection() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: dir.path().join("deferred-unmerge.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let source = ConversationId::new();
        let target = ConversationId::new();
        let gateway = crate::DeviceId::new();
        for id in [source, target] {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                    [id.to_string()],
                )
                .unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO conversation_merges VALUES(?,?)",
                params![source.to_string(), target.to_string()],
            )
            .unwrap();
        crate::set_meta(&store.conn, "compaction_backfill_complete", "0").unwrap();
        mark_rcs_reported(&store.conn, source).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rcs_link_eligibility_projection VALUES(?,?,'eligible',1,1,1,4)",
                params![gateway.to_string(), target.to_string()],
            )
            .unwrap();
        converge(&mut store.conn, 8).unwrap();
        let merged: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=? AND target_id=?)",
                params![source.to_string(), target.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            merged,
            "unmerge must wait for the unproven target projection"
        );
        store
            .conn
            .execute(
                "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)",
                params![
                    gateway.to_string(),
                    4,
                    format!("rcs-link-eligibility:{gateway}:{source}")
                ],
            )
            .unwrap();
        converge(&mut store.conn, 8).unwrap();
        let merged: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=? AND target_id=?)",
                params![source.to_string(), target.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!merged);
        let on_source: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=? AND eligibility='eligible')",
                [source.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let on_target: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?)",
                [target.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(on_source);
        assert!(!on_target);
    }

    #[test]
    fn delayed_eligibility_provenance_preserves_merge_until_proven_or_backfilled() {
        for (unrelated, finish_backfill) in [(true, false), (false, false), (false, true)] {
            let dir = tempfile::TempDir::new().unwrap();
            let client = crate::Client::open(
                crate::ClientConfig {
                    database_path: dir.path().join("delayed.db"),
                    vault_id: crate::VaultId::new(),
                    device_id: crate::DeviceId::new(),
                },
                crate::DatabaseKey::new(&[3; 32]).unwrap(),
            )
            .unwrap();
            let mut store = client.lock().unwrap();
            let source = ConversationId::new();
            let target = ConversationId::new();
            let gateway = crate::DeviceId::new();
            let conn = &store.conn;
            crate::set_meta(conn, "compaction_backfill_complete", "0").unwrap();
            conn.execute(
                "INSERT INTO conversation_merges VALUES(?,?)",
                params![source.to_string(), target.to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO rcs_link_eligibility_projection VALUES(?,?,'eligible',1,2,3,4)",
                params![gateway.to_string(), target.to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO rcs_conversation_metadata VALUES(?,'rcs',1,0,1,?,?,6)",
                params![target.to_string(), gateway.to_string(), gateway.to_string()],
            )
            .unwrap();
            if unrelated {
                conn.execute("INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)", params![gateway.to_string(), 5, format!("rcs-link-eligibility:{gateway}:{}", ConversationId::new())]).unwrap();
            }
            converge(&mut store.conn, 1).unwrap();
            let conn = &store.conn;
            assert!(
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?)",
                    [source.to_string()],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap()
            );
            assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
            assert_eq!(
                crate::get_meta(conn, &format!("conversation_rcs_reported:{target}")).unwrap(),
                None
            );
            crate::set_meta(conn, &format!("conversation_rcs_reported:{target}"), "1").unwrap();
            crate::set_meta(conn, &format!("conversation_rcs_reported:{source}"), "1").unwrap();
            if finish_backfill {
                crate::set_meta(conn, "compaction_backfill_complete", "1").unwrap();
            } else {
                conn.execute("INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?)", params![gateway.to_string(), 4, format!("rcs-link-eligibility:{gateway}:{source}")]).unwrap();
            }
            converge(&mut store.conn, 1).unwrap();
            let conn = &store.conn;
            assert!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
            assert_eq!(
                crate::get_meta(conn, &format!("conversation_rcs_reported:{target}")).unwrap(),
                None
            );
            if finish_backfill {
                assert_eq!(
                    crate::get_meta(conn, &format!("conversation_rcs_reported:{source}")).unwrap(),
                    None
                );
            }
            if finish_backfill {
                assert!(
                    conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?)",
                        [source.to_string()],
                        |r| r.get::<_, bool>(0)
                    )
                    .unwrap()
                );
                assert_eq!(
                    crate::get_meta(conn, "conversation_merge_rcs_repair_v1")
                        .unwrap()
                        .as_deref(),
                    Some("1")
                );
                assert!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?)", [target.to_string()], |r| r.get::<_, bool>(0)).unwrap());
            } else {
                assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE conversation_id=?)", [source.to_string()], |r| r.get::<_, bool>(0)).unwrap());
                // Target still holds its unproven metadata row, so the unmerge stays deferred until backfill completes.
                assert!(
                    conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?)",
                        [source.to_string()],
                        |r| r.get::<_, bool>(0)
                    )
                    .unwrap()
                );
            }
        }
    }

    #[test]
    fn merge_keeps_original_message_ids_and_flattens_lower_survivor() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("merge.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let mut ids = [
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
        ];
        ids.sort_by_key(ToString::to_string);
        for (index, id) in ids.iter().enumerate() {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                params![format!("message-{index}"), id.to_string(), "device", 1, "{}"],
            ).unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO conversation_pins VALUES(?,1,1,'a','a',1)",
                [ids[2].to_string()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_pins VALUES(?,0,2,'b','b',2)",
                [ids[1].to_string()],
            )
            .unwrap();
        let source_draft = crate::DraftId::new();
        let target_draft = crate::DraftId::new();
        for (draft, conversation, text) in [
            (target_draft, ids[1], "survivor draft"),
            (source_draft, ids[2], "source draft"),
        ] {
            store.conn.execute(
                "INSERT INTO compose_drafts(draft_id,conversation_id,text,recipients,attachment_ids,route,revision) VALUES(?,?,?,'[]','[]',NULL,1)",
                params![draft.to_string(), conversation.to_string(), text],
            ).unwrap();
        }
        let source = ids[2].to_string();
        store
            .conn
            .execute(
                "INSERT INTO addresses(address,conversation_id) VALUES('+14155552671',?)",
                [&source],
            )
            .unwrap();
        store.conn.execute("INSERT INTO mms_thread_conversations VALUES('device','generation','sim','thread',?)", [&source]).unwrap();
        store.conn.execute("INSERT INTO banner_candidates(id,kind,conversation_id,title,body,created_at) VALUES('banner','message',?,'title','body',1)", [&source]).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_folders VALUES(?,'spam',NULL,3,'writer','producer',3)",
                [&source],
            )
            .unwrap();
        store.conn.execute("INSERT INTO sms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,source_row_fingerprint,direction,conversation_id,input,state,reason,message_id,source_sequence,local_order) VALUES('sms','generation','sim','provider','fingerprint','incoming',?,'{}','pending',NULL,'message',7,1)", [&source]).unwrap();
        store.conn.execute("INSERT INTO mms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,direction,conversation_id,input,state,reason,message_id,source_sequence,local_order) VALUES('mms','generation','sim','provider','incoming',?,'{}','pending',NULL,'message',8,1)", [&source]).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
                params![ids[2].to_string(), ids[1].to_string()],
            )
            .unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        let preserved: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM draft_sync_conflicts WHERE draft_id=? AND remote_draft_id=?",
                params![target_draft.to_string(), source_draft.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(preserved, 1);
        store
            .conn
            .execute(
                "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
                params![ids[1].to_string(), ids[0].to_string()],
            )
            .unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        for table in ["addresses", "mms_thread_conversations", "banner_candidates"] {
            let conversation: String = store
                .conn
                .query_row(
                    &format!("SELECT conversation_id FROM {table} LIMIT 1"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(conversation, ids[0].to_string(), "{table}");
        }
        for table in [
            "sms_acquisitions",
            "mms_acquisitions",
            "conversation_folders",
        ] {
            let conversation: String = store
                .conn
                .query_row(
                    &format!("SELECT conversation_id FROM {table} LIMIT 1"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(conversation, source, "{table}");
        }
        assert_eq!(survivor(&store.conn, ids[2]).unwrap(), ids[0]);
        let unchanged: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE effective_conversation_id=? AND conversation_id<>effective_conversation_id",
            [ids[0].to_string()], |row| row.get(0),
        ).unwrap();
        assert_eq!(unchanged, 2);
        let pin: (bool, i64) = store
            .conn
            .query_row(
                "SELECT pinned,logical_revision FROM conversation_pins WHERE conversation_id=?",
                [ids[1].to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(pin, (false, 2));
    }

    #[test]
    fn schema_conversation_columns_are_classified() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("schema.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let tables: Vec<String> = store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let classified = [
            "messages",
            "conversation_counterparts",
            "conversation_counterpart_messages",
            "conversation_merge_jobs",
            "conversation_merge_job_members",
            "conversation_message_counts",
            "conversation_unresolved_counts",
            "addresses",
            "mms_thread_conversations",
            "banner_candidates",
            "sender_unblock_requests",
            "provider_folder_writes",
            "conversation_pins",
            "conversation_nicknames",
            "conversation_folders",
            "drafts",
            "compose_drafts",
            "compose_draft_redirects",
            "sms_acquisitions",
            "mms_acquisitions",
            "rcs_mirror_ids",
            "rcs_conversation_mappings",
            "rcs_group_mapping",
            "conversation_group_members",
            "conversation_group_message_rosters",
            "conversation_group_rosters",
            "conversation_group_target_rosters",
            "conversation_group_target_roster_dirty",
            "suppressed_duplicate_messages",
            "duplicate_suppression_dirty",
            // Snapshot staging and message payload readers map IDs at projection/read time.
            "projection_conversation_pins",
            "projection_conversation_nicknames",
            "projection_conversation_folders",
            "projection_sender_unblock_requests",
            "projection_rcs_conversation_metadata",
            "local_search_fts",
            "reaction_requests",
            "message_reactions",
            "reaction_sets_staged",
            // Synced 1:1 RCS threads are targets, never sources; RCS and group state is never rewritten.
            "group_member_change_requests",
            "group_name_change_requests",
            "rcs_mapping_proofs",
            "rcs_send_ledger",
            "rcs_media_caption_ledger",
            "rcs_link_eligibility_projection",
            "rcs_lane_ownership",
            "rcs_message_identities",
            "rcs_read_effects",
            "rcs_read_watermarks",
            "rcs_provider_detectors",
            "rcs_conversation_metadata",
            "conversation_group_meta",
            "rcs_group_participants",
            "rcs_group_create_ledger",
            "conversation_group_notices",
            // Network records are keyed by their connector identity and are never merged.
            "network_conversations",
            "network_messages",
            "network_read_watermarks",
            "network_send_requests",
            // Quarantined network projections are retained as history and never merged.
            "legacy_network_conversations",
            "legacy_network_messages",
            "legacy_network_read_watermarks",
        ];
        let mut unknown = Vec::new();
        for table in tables {
            let mut statement = store
                .conn
                .prepare(&format!(
                    "PRAGMA table_info(\"{}\")",
                    table.replace('"', "\"\"")
                ))
                .unwrap();
            let columns: Vec<String> = statement
                .query_map([], |row| row.get(1))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            if columns
                .iter()
                .any(|column| column.contains("conversation_id"))
                && !classified.contains(&table.as_str())
            {
                unknown.push(table);
            }
        }
        assert!(
            unknown.is_empty(),
            "unclassified conversation tables: {unknown:?}"
        );
    }

    #[test]
    fn convergence_selects_lowest_eligible_pair() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("selection.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let mut ids = [ConversationId::new(), ConversationId::new()];
        ids.sort_by_key(ToString::to_string);
        for id in ids {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                    [id.to_string()],
                )
                .unwrap();
        }
        assert!(converge(&mut store.conn, 1).unwrap());
        assert!(converge(&mut store.conn, 1).unwrap());
        assert!(!converge(&mut store.conn, 1).unwrap());
        assert_eq!(survivor(&store.conn, ids[1]).unwrap(), ids[0]);
    }

    #[test]
    fn legacy_conflict_is_visible_through_public_draft_status() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("legacy.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let target = ConversationId::new();
        let source = ConversationId::new();
        let draft = {
            let mut store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO drafts VALUES(?,'target text',1)",
                    [target.to_string()],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO drafts VALUES(?,'source text',2)",
                    [source.to_string()],
                )
                .unwrap();
            merge_pair(&mut store.conn, target, source).unwrap();
            crate::load_compose_draft(&store.conn, "conversation_id", &target.to_string())
                .unwrap()
                .unwrap()
        };
        let status = client.draft_sync_status(draft.draft_id).unwrap();
        assert_eq!(draft.text, "target text");
        assert_eq!(status.conflicts.len(), 1);
        assert_eq!(status.conflicts[0].text, "source text");
    }

    #[test]
    fn job_moves_only_budgeted_rows_and_resumes_after_new_insertion() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("jobs.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let target = ConversationId::new();
        let source = ConversationId::new();
        for id in [target, source] {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        for index in 0..(MERGE_MOVE_ROWS * 2 + 7) {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                params![format!("row-{index}"),source.to_string(),"device",index,"{}"],
            ).unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
                params![source.to_string(), target.to_string()],
            )
            .unwrap();
        assert!(converge(&mut store.conn, 1).unwrap());
        let moved: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE effective_conversation_id=?",
                [target.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(moved, MERGE_MOVE_ROWS);
        store.conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES('late',?,'device',9999,'{}',0)",
            [source.to_string()],
        ).unwrap();
        for _ in 0..25 {
            if survivor(&store.conn, source).unwrap() == target {
                break;
            }
            converge(&mut store.conn, 1).unwrap();
        }
        assert_eq!(survivor(&store.conn, source).unwrap(), target);
        let count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE effective_conversation_id=?",
                [target.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, MERGE_MOVE_ROWS * 2 + 8);
    }

    #[test]
    fn mms_own_address_arrival_revisits_unresolved_summary() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("mms-own.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        let conversation = ConversationId::new();
        let message = MessagePayload {
            reply_to: None,
            record: crate::MessageRecord {
                message_id: crate::MessageId::new(),
                conversation_id: conversation,
                source_sequence: crate::SourceSequence(1),
                attachments: vec![],
            },
            source_device_id: device,
            provider_message_id: None,
            sender_address: Some("+14155552671".into()),
            recipients: vec!["+14155552672".into()],
            subject: None,
            body: "hi".into(),
            transport: Transport::Mms,
            direction: Direction::Incoming,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: Some(crate::MmsContext {
                source_generation: "generation".into(),
                subscription_id: "sim".into(),
                provider_thread_id: None,
            }),
        };
        store.conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
            params![message.record.message_id.to_string(), conversation.to_string(), device.to_string(), 1, serde_json::to_string(&message).unwrap()],
        ).unwrap();
        summarize(&store.conn, &message).unwrap();
        for index in 1..=UNRESOLVED_RESUMMARIZE_ROWS {
            let mut next = message.clone();
            next.record.message_id = crate::MessageId::new();
            next.record.source_sequence = crate::SourceSequence(index as u64 + 1);
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                params![next.record.message_id.to_string(), conversation.to_string(), device.to_string(), index + 1, serde_json::to_string(&next).unwrap()],
            ).unwrap();
            summarize(&store.conn, &next).unwrap();
        }
        assert!(!eligible(&store.conn, conversation).unwrap());
        store.conn.execute(
            "INSERT INTO mms_own_addresses(source_device_id,subscription_id,address,revision) VALUES(?,'sim','+14155552672',1)",
            [device.to_string()],
        ).unwrap();
        assert!(resummarize_unresolved(&mut store.conn).unwrap());
        let remaining: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM conversation_counterpart_messages WHERE unresolved=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 1);
        assert!(!eligible(&store.conn, conversation).unwrap());
        assert!(resummarize_unresolved(&mut store.conn).unwrap());
        assert!(eligible(&store.conn, conversation).unwrap());
        let mut second = message.clone();
        second.record.message_id = crate::MessageId::new();
        second.record.conversation_id = ConversationId::new();
        summarize(&store.conn, &second).unwrap();
        assert!(eligible(&store.conn, second.record.conversation_id).unwrap());
    }

    #[test]
    fn maintenance_is_reported_until_idle_history_converges() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("maintenance.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut ids = [ConversationId::new(), ConversationId::new()];
        ids.sort_by_key(ToString::to_string);
        {
            let store = client.lock().unwrap();
            for id in ids {
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                        params![id.to_string(), "+14155552671"],
                    )
                    .unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                        [id.to_string()],
                    )
                    .unwrap();
            }
            for index in 0..24 {
                let id = format!("maintenance-{index}");
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                    params![id, ids[1].to_string(), "device", index, "{}"],
                ).unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_counterpart_messages(message_id) VALUES(?)",
                        [&id],
                    )
                    .unwrap();
            }
        }
        for _ in 0..30 {
            if !client.sync_work_status().unwrap().pending_apply {
                break;
            }
            client.apply_pending(8).unwrap();
        }
        assert!(!client.sync_work_status().unwrap().pending_apply);
        assert_eq!(client.conversation_redirect(ids[1]).unwrap(), Some(ids[0]));
    }

    #[test]
    fn lower_survivor_retargets_an_in_progress_job() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("retarget.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let mut ids = [
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
        ];
        ids.sort_by_key(ToString::to_string);
        for id in [ids[1], ids[2]] {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        for index in 0..(MERGE_MOVE_ROWS + 1) {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                params![format!("retarget-{index}"), ids[2].to_string(), "device", index, "{}"],
            ).unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
                params![ids[2].to_string(), ids[1].to_string()],
            )
            .unwrap();
        assert!(merge_step(&mut store.conn).unwrap());
        store
            .conn
            .execute(
                "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                params![ids[0].to_string(), "+14155552671"],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_message_counts VALUES(?,0,0)",
                [ids[0].to_string()],
            )
            .unwrap();
        assert!(merge_step(&mut store.conn).unwrap());
        let target: String = store
            .conn
            .query_row(
                "SELECT target_id FROM conversation_merge_jobs WHERE source_id=?",
                [ids[2].to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(target, ids[0].to_string());
        while merge_step(&mut store.conn).unwrap() {}
        assert_eq!(survivor(&store.conn, ids[2]).unwrap(), ids[0]);
        let count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE effective_conversation_id=?",
                [ids[0].to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, MERGE_MOVE_ROWS + 1);
    }

    #[test]
    fn ineligible_source_reverts_partial_job_before_publishing() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("revert.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let target = ConversationId::new();
        let source = ConversationId::new();
        for id in [target, source] {
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                    params![id.to_string(), "+14155552671"],
                )
                .unwrap();
        }
        for index in 0..(MERGE_MOVE_ROWS + 1) {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,'device',?,'{}',0)",
                params![format!("revert-{index}"), source.to_string(), index],
            ).unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
                params![source.to_string(), target.to_string()],
            )
            .unwrap();
        assert!(merge_step(&mut store.conn).unwrap());
        store
            .conn
            .execute(
                "UPDATE conversation_counterparts SET has_group=1 WHERE conversation_id=?",
                [source.to_string()],
            )
            .unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        assert_eq!(survivor(&store.conn, source).unwrap(), source);
        let restored: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE effective_conversation_id=?",
                [source.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(restored, MERGE_MOVE_ROWS + 1);
    }

    #[test]
    fn final_chunk_publishes_redirect_before_source_disappears() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("atomic-final.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let target = ConversationId::new();
        let source = ConversationId::new();
        {
            let store = client.lock().unwrap();
            for id in [target, source] {
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_counterparts VALUES(?,?,1,1,0,1)",
                        params![id.to_string(), "+14155552671"],
                    )
                    .unwrap();
            }
            for index in 0..(MERGE_MOVE_ROWS + 1) {
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,'device',?,'{}',0)",
                    params![format!("atomic-{index}"), source.to_string(), index],
                ).unwrap();
            }
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
                    params![source.to_string(), target.to_string()],
                )
                .unwrap();
        }
        for _ in 0..8 {
            let listed = client
                .list_conversations()
                .unwrap()
                .iter()
                .any(|item| item.conversation_id == source);
            let redirect = client.conversation_redirect(source).unwrap();
            assert!(listed || redirect == Some(target));
            if redirect.is_some() {
                break;
            }
            let mut store = client.lock().unwrap();
            assert!(merge_step(&mut store.conn).unwrap());
        }
        assert_eq!(client.conversation_redirect(source).unwrap(), Some(target));
        assert!(
            !client
                .list_conversations()
                .unwrap()
                .iter()
                .any(|item| item.conversation_id == source)
        );
    }

    fn group_test_client(name: &str) -> (tempfile::TempDir, crate::Client) {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join(name),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        (directory, client)
    }

    fn group_mms(
        conversation: ConversationId,
        device: crate::DeviceId,
        direction: Direction,
        sender: Option<&str>,
        recipients: &[&str],
        subscription: &str,
    ) -> MessagePayload {
        MessagePayload {
            reply_to: None,
            record: crate::MessageRecord {
                message_id: crate::MessageId::new(),
                conversation_id: conversation,
                source_sequence: crate::SourceSequence(1),
                attachments: vec![],
            },
            source_device_id: device,
            provider_message_id: None,
            sender_address: sender.map(str::to_owned),
            recipients: recipients
                .iter()
                .map(|address| (*address).to_owned())
                .collect(),
            subject: None,
            body: "group".into(),
            transport: Transport::Mms,
            direction,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: Some(crate::MmsContext {
                source_generation: "generation".into(),
                subscription_id: subscription.into(),
                provider_thread_id: None,
            }),
        }
    }

    fn add_own_address(
        conn: &Connection,
        device: crate::DeviceId,
        subscription: &str,
        address: &str,
    ) {
        conn.execute(
            "INSERT INTO mms_own_addresses(source_device_id,subscription_id,address,revision) VALUES(?,?,?,1)",
            params![device.to_string(), subscription, address],
        )
        .unwrap();
    }

    fn insert_message_row(conn: &Connection, message: &MessagePayload) {
        conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
            params![
                message.record.message_id.to_string(),
                message.record.conversation_id.to_string(),
                message.source_device_id.to_string(),
                1,
                serde_json::to_string(message).unwrap()
            ],
        )
        .unwrap();
    }

    fn group_roster_row(
        conn: &Connection,
        conversation: ConversationId,
    ) -> Option<(Option<String>, i64, bool, i64)> {
        conn.query_row(
            "SELECT roster_key,member_count,carrier_only,message_count FROM conversation_group_rosters WHERE conversation_id=?",
            [conversation.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn group_roster_ledger_tracks_uniformity_and_rejects_mixed_or_rcs() {
        let (_directory, client) = group_test_client("group-ledger.db");
        let store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", "+14155552672");
        let all_own = vault_own_addresses(&store.conn, "US").unwrap();
        let group = ConversationId::new();
        let incoming = group_mms(
            group,
            device,
            Direction::Incoming,
            Some("+14155552671"),
            &["+14155552672", "+14155552673"],
            "sim",
        );
        let outgoing = group_mms(
            group,
            device,
            Direction::Outgoing,
            None,
            &["+14155552671", "+14155552673"],
            "sim",
        );
        assert_eq!(
            group_roster_for_message(
                &store.conn,
                &incoming,
                "US",
                &mut conversation_match::OwnAddressCache::new(),
                &all_own,
            )
            .unwrap(),
            (Some("+14155552671,+14155552673".to_owned()), true)
        );
        summarize(&store.conn, &incoming).unwrap();
        summarize(&store.conn, &outgoing).unwrap();
        assert_eq!(
            group_roster_row(&store.conn, group),
            Some((Some("+14155552671,+14155552673".into()), 2, true, 2))
        );

        let mixed = group_mms(
            group,
            device,
            Direction::Incoming,
            Some("+14155552671"),
            &["+14155552672", "+14155552674"],
            "sim",
        );
        summarize(&store.conn, &mixed).unwrap();
        assert_eq!(
            group_roster_row(&store.conn, group),
            Some((None, 0, true, 3))
        );

        let rcs_conversation = ConversationId::new();
        let mut rcs = group_mms(
            rcs_conversation,
            device,
            Direction::Incoming,
            Some("+14155552671"),
            &["+14155552673"],
            "sim",
        );
        rcs.transport = Transport::Rcs;
        rcs.mms_context = None;
        summarize(&store.conn, &rcs).unwrap();
        assert_eq!(
            group_roster_row(&store.conn, rcs_conversation),
            Some((None, 0, false, 1))
        );
    }

    #[test]
    fn group_roster_ledger_excludes_multi_phone_vault_own_number() {
        let (_directory, client) = group_test_client("group-vault.db");
        let store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        let other_device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", "+14155552672");
        add_own_address(&store.conn, other_device, "sim", "+14155552673");
        let all_own = vault_own_addresses(&store.conn, "US").unwrap();
        assert_eq!(all_own.len(), 2);

        let conversation = ConversationId::new();
        let message = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some("+14155552671"),
            &["+14155552672", "+14155552673"],
            "sim",
        );
        assert_eq!(
            group_roster_for_message(
                &store.conn,
                &message,
                "US",
                &mut conversation_match::OwnAddressCache::new(),
                &all_own,
            )
            .unwrap(),
            (None, true)
        );
        summarize(&store.conn, &message).unwrap();
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((None, 0, true, 1))
        );

        let other_conversation = ConversationId::new();
        let single_vault_phone = group_mms(
            other_conversation,
            device,
            Direction::Incoming,
            Some("+14155552671"),
            &["+14155552672", "+14155552674"],
            "sim",
        );
        summarize(&store.conn, &single_vault_phone).unwrap();
        assert_eq!(
            group_roster_row(&store.conn, other_conversation),
            Some((Some("+14155552671,+14155552674".into()), 2, true, 1))
        );
    }

    #[test]
    fn group_roster_generation_resummarizes_on_own_address_or_region_change() {
        let (_directory, client) = group_test_client("group-generation.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        let conversation = ConversationId::new();
        // The local-format recipient only canonicalizes to E.164 under the US identity region.
        let message = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some("+14155552671"),
            &["+14155552672", "4155552673"],
            "sim",
        );
        insert_message_row(&store.conn, &message);
        summarize(&store.conn, &message).unwrap();
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((None, 0, true, 1))
        );
        assert!(!stale_group_rosters_pending(&store.conn).unwrap());

        add_own_address(&store.conn, device, "sim", "+14155552672");
        assert!(stale_group_rosters_pending(&store.conn).unwrap());
        assert!(resummarize_stale_group_rosters(&mut store.conn).unwrap());
        assert!(!stale_group_rosters_pending(&store.conn).unwrap());
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((Some("+14155552671,+14155552673".into()), 2, true, 1))
        );
        assert!(!resummarize_stale_group_rosters(&mut store.conn).unwrap());

        store.conn.execute(
            "INSERT INTO contact_books(id,owner_device_id,generation,state,body,forgotten) VALUES('b',?,1,'active',?,0)",
            params![device.to_string(), r#"{"region":"GB"}"#],
        ).unwrap();
        assert!(stale_group_rosters_pending(&store.conn).unwrap());
        assert!(resummarize_stale_group_rosters(&mut store.conn).unwrap());
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((None, 0, true, 1))
        );
    }

    #[test]
    fn group_target_roster_syncs_from_group_members_and_dirty_drain() {
        let (_directory, client) = group_test_client("group-target.db");
        let mut store = client.lock().unwrap();
        let group = ConversationId::new();
        for address in ["+14155552671", "+14155552673"] {
            store.conn.execute(
                "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                params![group.to_string(), address],
            ).unwrap();
        }
        assert!(dirty_target_rosters_pending(&store.conn).unwrap());
        assert!(drain_dirty_target_rosters(&mut store.conn).unwrap());
        assert!(!dirty_target_rosters_pending(&store.conn).unwrap());
        assert!(!drain_dirty_target_rosters(&mut store.conn).unwrap());
        let target = |conn: &Connection| -> Option<(String, i64)> {
            conn.query_row(
                "SELECT roster_key,member_count FROM conversation_group_target_rosters WHERE conversation_id=?",
                [group.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .unwrap()
        };
        assert_eq!(
            target(&store.conn),
            Some(("+14155552671,+14155552673".into(), 2))
        );

        store.conn.execute(
            "DELETE FROM conversation_group_members WHERE conversation_id=? AND canonical_address=?",
            params![group.to_string(), "+14155552673"],
        ).unwrap();
        assert!(drain_dirty_target_rosters(&mut store.conn).unwrap());
        assert_eq!(target(&store.conn), None);
    }

    #[test]
    fn member_page_uses_conversation_order_index_without_sorting() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("query-plan.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let store = client.lock().unwrap();
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {MERGE_MEMBER_PAGE_SQL}"))
            .unwrap()
            .query_map(params!["conversation", 0, MERGE_MOVE_ROWS], |row| {
                row.get(3)
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|line| line.contains("messages_conversation")),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.contains("TEMP B-TREE")),
            "{plan:?}"
        );
    }

    const GROUP_SELF: &str = "+14155552672";
    const GROUP_SENDER: &str = "+14155552671";
    const GROUP_PEER: &str = "+14155552673";
    const GROUP_EXTRA: &str = "+14155552674";
    const TWIN_SENT_AT_MS: i64 = 1_700_000_000_000;

    fn settle_group_prerequisites(conn: &Connection) {
        crate::set_meta(conn, "conversation_counterpart_cursor", "1000000").unwrap();
        crate::set_meta(conn, "conversation_merge_rcs_repair_v1", "1").unwrap();
    }

    fn record_group_message(conn: &Connection, message: &MessagePayload, sequence: i64) {
        conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
            params![
                message.record.message_id.to_string(),
                message.record.conversation_id.to_string(),
                message.source_device_id.to_string(),
                sequence,
                serde_json::to_string(message).unwrap()
            ],
        )
        .unwrap();
        summarize(conn, message).unwrap();
    }

    /// Records `messages` carrier MMS rows whose roster is `GROUP_SENDER` and `GROUP_PEER`.
    fn record_carrier_group(
        conn: &Connection,
        device: crate::DeviceId,
        conversation: ConversationId,
        messages: usize,
    ) {
        for index in 0..messages {
            let message = group_mms(
                conversation,
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            record_group_message(conn, &message, index as i64 + 1);
        }
    }

    /// Records a carrier MMS and an RCS message in `target` with the same body and timestamp.
    fn record_suppression_twin(
        conn: &Connection,
        device: crate::DeviceId,
        carrier: ConversationId,
        target: ConversationId,
        body: &str,
        mms_sequence: i64,
        rcs_sequence: i64,
    ) -> crate::MessageId {
        let mut mms = group_mms(
            carrier,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, GROUP_PEER],
            "sim",
        );
        mms.body = body.to_owned();
        mms.sent_at_ms = Some(TWIN_SENT_AT_MS);
        record_group_message(conn, &mms, mms_sequence);
        let mms_id = mms.record.message_id;
        let mut rcs = group_mms(
            target,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_PEER],
            "sim",
        );
        rcs.transport = Transport::Rcs;
        rcs.mms_context = None;
        rcs.body = body.to_owned();
        rcs.sent_at_ms = Some(TWIN_SENT_AT_MS);
        record_group_message(conn, &rcs, rcs_sequence);
        mms_id
    }

    fn add_group_members(conn: &Connection, conversation: ConversationId, members: &[&str]) {
        for &member in members {
            conn.execute(
                "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                params![conversation.to_string(), member],
            )
            .unwrap();
        }
    }

    fn add_rcs_group_target(
        conn: &Connection,
        target: ConversationId,
        members: &[&str],
        state: &str,
    ) {
        add_group_members(conn, target, members);
        conn.execute(
            "INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES(?,?,'gateway',?,1,'digest',1,'token',1,1)",
            params![target.to_string(), format!("google-{target}"), state],
        )
        .unwrap();
    }

    fn set_rcs_state(conn: &Connection, target: ConversationId, state: &str) {
        conn.execute(
            "UPDATE rcs_group_mapping SET state=? WHERE conversation_id=?",
            params![state, target.to_string()],
        )
        .unwrap();
    }

    fn add_thread(
        conn: &Connection,
        device: crate::DeviceId,
        provider_thread_id: &str,
        conversation: ConversationId,
    ) {
        conn.execute(
            "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,'generation','sim',?,?)",
            params![
                device.to_string(),
                provider_thread_id,
                conversation.to_string()
            ],
        )
        .unwrap();
    }

    fn thread_owner(conn: &Connection, provider_thread_id: &str) -> String {
        conn.query_row(
            "SELECT conversation_id FROM mms_thread_conversations WHERE provider_thread_id=?",
            [provider_thread_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn moved_thread_count(
        conn: &Connection,
        source: ConversationId,
        provider_thread_id: &str,
    ) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM conversation_merge_moved_threads WHERE source_id=? AND provider_thread_id=?",
            params![source.to_string(), provider_thread_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn merge_kind_of(conn: &Connection, source: ConversationId) -> Option<String> {
        conn.query_row(
            "SELECT kind FROM conversation_merge_kinds WHERE source_id=?",
            [source.to_string()],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn group_rcs_merges_carrier_group_deletes_source_addresses_and_moves_threads() {
        let (_directory, client) = group_test_client("group-rcs-merge.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let carrier = ConversationId::new();
        let target = ConversationId::new();
        record_carrier_group(&store.conn, device, carrier, 2);
        add_rcs_group_target(&store.conn, target, &[GROUP_SENDER, GROUP_PEER], "live");
        store
            .conn
            .execute(
                "INSERT INTO addresses(address,conversation_id) VALUES(?,?)",
                params![GROUP_SENDER, carrier.to_string()],
            )
            .unwrap();
        add_thread(&store.conn, device, "t-carrier", carrier);
        assert!(!converge(&mut store.conn, 512).unwrap());

        assert_eq!(survivor(&store.conn, carrier).unwrap(), target);
        assert_eq!(
            merge_kind_of(&store.conn, carrier).as_deref(),
            Some("group_rcs")
        );
        let addresses: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM addresses WHERE conversation_id IN (?1,?2)",
                params![carrier.to_string(), target.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(addresses, 0);
        assert_eq!(thread_owner(&store.conn, "t-carrier"), target.to_string());
        assert_eq!(moved_thread_count(&store.conn, carrier, "t-carrier"), 1);
    }

    #[test]
    fn group_rcs_retains_withdrawn_and_unmerges_on_roster_change_or_second_active_rcs() {
        let (_directory, client) = group_test_client("group-rcs-retain.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let target = ConversationId::new();
        let carrier = ConversationId::new();
        add_rcs_group_target(&store.conn, target, &[GROUP_SENDER, GROUP_PEER], "live");
        add_thread(&store.conn, device, "t-target", target);
        record_carrier_group(&store.conn, device, carrier, 2);
        add_thread(&store.conn, device, "t-carrier", carrier);
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, carrier).unwrap(), target);

        // A withdrawn RCS target keeps the carrier group merged.
        set_rcs_state(&store.conn, target, "withdrawn");
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, carrier).unwrap(), target);

        // A target roster that diverges from the carrier roster unmerges only the carrier's thread.
        add_group_members(&store.conn, target, &[GROUP_EXTRA]);
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, carrier).unwrap(), carrier);
        assert_eq!(thread_owner(&store.conn, "t-carrier"), carrier.to_string());
        assert_eq!(thread_owner(&store.conn, "t-target"), target.to_string());
        assert_eq!(moved_thread_count(&store.conn, carrier, "t-carrier"), 0);

        // A second active RCS group with the same roster merges the carrier, then a third unmerges it.
        let second = ConversationId::new();
        add_rcs_group_target(&store.conn, second, &[GROUP_SENDER, GROUP_PEER], "live");
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, carrier).unwrap(), second);
        let third = ConversationId::new();
        add_rcs_group_target(&store.conn, third, &[GROUP_SENDER, GROUP_PEER], "live");
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, carrier).unwrap(), carrier);
        assert_eq!(thread_owner(&store.conn, "t-carrier"), carrier.to_string());
        assert_eq!(thread_owner(&store.conn, "t-target"), target.to_string());
    }

    #[test]
    fn group_carrier_merges_to_lowest_uuid_upgrades_to_rcs_and_preserves_nested_moved_threads() {
        let (_directory, client) = group_test_client("group-carrier-nested.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let first = ConversationId::new();
        let second = ConversationId::new();
        let (low, high) = if first.to_string() < second.to_string() {
            (first, second)
        } else {
            (second, first)
        };
        record_carrier_group(&store.conn, device, low, 2);
        record_carrier_group(&store.conn, device, high, 2);
        add_thread(&store.conn, device, "t-low", low);
        add_thread(&store.conn, device, "t-high", high);
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, high).unwrap(), low);
        assert_eq!(
            merge_kind_of(&store.conn, high).as_deref(),
            Some("group_carrier")
        );

        let target = ConversationId::new();
        add_rcs_group_target(&store.conn, target, &[GROUP_SENDER, GROUP_PEER], "live");
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, low).unwrap(), target);
        assert_eq!(survivor(&store.conn, high).unwrap(), target);
        assert_eq!(
            merge_kind_of(&store.conn, low).as_deref(),
            Some("group_rcs")
        );
        assert_eq!(
            merge_kind_of(&store.conn, high).as_deref(),
            Some("group_rcs")
        );
        assert_eq!(moved_thread_count(&store.conn, low, "t-low"), 1);
        assert_eq!(moved_thread_count(&store.conn, high, "t-high"), 1);
        assert_eq!(moved_thread_count(&store.conn, low, "t-high"), 0);

        // Unmerging the middle carrier restores only its own thread; the nested child keeps its thread.
        begin_unmerge(&mut store.conn, &low.to_string(), &target.to_string()).unwrap();
        while merge_step(&mut store.conn).unwrap() {}
        assert_eq!(survivor(&store.conn, low).unwrap(), low);
        assert_eq!(survivor(&store.conn, high).unwrap(), target);
        assert_eq!(thread_owner(&store.conn, "t-low"), low.to_string());
        assert_eq!(thread_owner(&store.conn, "t-high"), target.to_string());
        assert_eq!(moved_thread_count(&store.conn, low, "t-low"), 0);
        assert_eq!(moved_thread_count(&store.conn, high, "t-high"), 1);
    }

    #[test]
    fn group_unmerge_clears_departed_source_suppression_immediately_during_bounded_revert() {
        let (_directory, client) = group_test_client("group-unmerge-suppression.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let target = ConversationId::new();
        add_rcs_group_target(&store.conn, target, &[GROUP_SENDER, GROUP_PEER], "live");
        let departed = ConversationId::new();
        let surviving = ConversationId::new();
        record_carrier_group(&store.conn, device, departed, MERGE_MOVE_ROWS as usize + 3);
        let departed_twin = record_suppression_twin(
            &store.conn,
            device,
            departed,
            target,
            "twin-departed",
            MERGE_MOVE_ROWS + 4,
            1,
        );
        record_carrier_group(&store.conn, device, surviving, 1);
        let surviving_twin = record_suppression_twin(
            &store.conn,
            device,
            surviving,
            target,
            "twin-surviving",
            2,
            2,
        );
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, departed).unwrap(), target);
        assert_eq!(survivor(&store.conn, surviving).unwrap(), target);
        crate::duplicate_suppression::enqueue_dirty(&store.conn, &target.to_string()).unwrap();
        crate::duplicate_suppression::reconcile_dirty(&mut store.conn, 8).unwrap();
        assert!(crate::duplicate_suppression::is_suppressed(&store.conn, departed_twin).unwrap());
        assert!(crate::duplicate_suppression::is_suppressed(&store.conn, surviving_twin).unwrap());

        // Dropping the departed roster makes only its edge invalid; one pass runs just `begin_unmerge`.
        store
            .conn
            .execute(
                "UPDATE conversation_group_rosters SET roster_key=NULL WHERE conversation_id=?",
                [departed.to_string()],
            )
            .unwrap();
        converge(&mut store.conn, 1).unwrap();
        // The bounded pass only began the revert, so the departed twin still points at the target.
        let departed_effective: String = store
            .conn
            .query_row(
                "SELECT effective_conversation_id FROM messages WHERE id=?",
                [departed_twin.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(departed_effective, target.to_string());
        // Reconcile the target directly against the unmoved departed twin.
        crate::duplicate_suppression::enqueue_dirty(&store.conn, &target.to_string()).unwrap();
        assert!(!crate::duplicate_suppression::reconcile_dirty(&mut store.conn, 1).unwrap());
        assert!(!crate::duplicate_suppression::is_suppressed(&store.conn, departed_twin).unwrap());
        assert!(crate::duplicate_suppression::is_suppressed(&store.conn, surviving_twin).unwrap());
        // A matching RCS message arriving mid-revert must not suppress the departed carrier twin.
        let mut late_rcs = group_mms(
            target,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_PEER],
            "sim",
        );
        late_rcs.transport = Transport::Rcs;
        late_rcs.mms_context = None;
        late_rcs.body = "twin-departed".into();
        late_rcs.sent_at_ms = Some(TWIN_SENT_AT_MS);
        record_group_message(&store.conn, &late_rcs, MERGE_MOVE_ROWS + 9);
        crate::duplicate_suppression::on_message_inserted(&store.conn, &late_rcs).unwrap();
        assert!(!crate::duplicate_suppression::is_suppressed(&store.conn, departed_twin).unwrap());
        assert!(crate::duplicate_suppression::is_suppressed(&store.conn, surviving_twin).unwrap());
        assert_eq!(survivor(&store.conn, departed).unwrap(), departed);
        assert!(!crate::duplicate_suppression::is_suppressed(&store.conn, departed_twin).unwrap());
        assert!(crate::duplicate_suppression::is_suppressed(&store.conn, surviving_twin).unwrap());
        let state: String = store
            .conn
            .query_row(
                "SELECT state FROM conversation_merge_jobs WHERE source_id=?",
                [departed.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "reverting");
    }

    #[test]
    fn group_carrier_excludes_capture_mirror_and_multi_phone_own_address() {
        let roster = "+14155552671,+14155552673";
        {
            let (_directory, client) = group_test_client("group-capture.db");
            let store = client.lock().unwrap();
            let device = crate::DeviceId::new();
            add_own_address(&store.conn, device, "sim", GROUP_SELF);
            settle_group_prerequisites(&store.conn);
            let captured = ConversationId::new();
            let peer = ConversationId::new();
            record_carrier_group(&store.conn, device, captured, 2);
            record_carrier_group(&store.conn, device, peer, 2);
            store
                .conn
                .execute(
                    "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'capture','message',1)",
                    [captured.to_string()],
                )
                .unwrap();
            assert_eq!(
                eligible_carrier_group(&store.conn, captured, false).unwrap(),
                None
            );
            assert_eq!(
                eligible_carrier_group(&store.conn, captured, true).unwrap(),
                Some(roster.to_owned())
            );
            assert_eq!(
                eligible_carrier_group(&store.conn, peer, false).unwrap(),
                Some(roster.to_owned())
            );
            assert!(group_carrier_candidate(&store.conn).unwrap().is_none());

            let target = ConversationId::new();
            add_rcs_group_target(&store.conn, target, &[GROUP_SENDER, GROUP_PEER], "live");
            sync_group_target_roster(&store.conn, target).unwrap();
            assert!(group_rcs_candidate(&store.conn).unwrap().is_some());
        }
        {
            let (_directory, client) = group_test_client("group-multi-phone.db");
            let store = client.lock().unwrap();
            let device = crate::DeviceId::new();
            let other_device = crate::DeviceId::new();
            add_own_address(&store.conn, device, "sim", GROUP_SELF);
            add_own_address(&store.conn, other_device, "sim", GROUP_PEER);
            let conversation = ConversationId::new();
            let message = group_mms(
                conversation,
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            record_group_message(&store.conn, &message, 1);
            assert_eq!(
                group_roster_row(&store.conn, conversation),
                Some((None, 0, true, 1))
            );
            assert!(
                eligible_carrier_group(&store.conn, conversation, false)
                    .unwrap()
                    .is_none()
            );
            assert!(group_carrier_candidate(&store.conn).unwrap().is_none());
        }
    }

    #[test]
    fn converge_is_read_only_when_settled_with_empty_unmerge_dirty() {
        let (_directory, client) = group_test_client("converge-read-only.db");
        let mut store = client.lock().unwrap();
        settle_group_prerequisites(&store.conn);
        while converge(&mut store.conn, 8).unwrap() {}
        store.conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let settled = converge(&mut store.conn, 8);
        store.conn.execute_batch("PRAGMA query_only = OFF").unwrap();
        assert!(!settled.unwrap());
    }

    fn data_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn child_unmerge_during_parent_move_does_not_stall_convergence() {
        let (_directory, client) = group_test_client("child-unmerge-stall.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let first = ConversationId::new();
        let second = ConversationId::new();
        let (parent, child) = if first.to_string() < second.to_string() {
            (first, second)
        } else {
            (second, first)
        };
        record_carrier_group(&store.conn, device, parent, MERGE_MOVE_ROWS as usize + 3);
        record_carrier_group(&store.conn, device, child, 2);
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, child).unwrap(), parent);

        let target = ConversationId::new();
        add_rcs_group_target(&store.conn, target, &[GROUP_SENDER, GROUP_PEER], "live");
        sync_group_target_roster(&store.conn, target).unwrap();
        // One pass creates the parent's moving job without finishing it.
        converge(&mut store.conn, 1).unwrap();
        // Disqualify the child while the parent move is in flight.
        store
            .conn
            .execute(
                "UPDATE conversation_group_rosters SET roster_key=NULL WHERE conversation_id=?",
                [child.to_string()],
            )
            .unwrap();
        assert!(!converge(&mut store.conn, 100).unwrap());
        assert_eq!(survivor(&store.conn, child).unwrap(), child);
        assert_eq!(survivor(&store.conn, parent).unwrap(), target);
    }

    #[test]
    fn group_roster_for_message_does_not_strip_distinct_country_suffix_collision() {
        let (_directory, client) = group_test_client("group-suffix-collision.db");
        let store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        // The SIM's own number is stored nationally; "US" canonicalizes it to GROUP_SELF.
        add_own_address(&store.conn, device, "sim", "4155552672");
        let all_own = vault_own_addresses(&store.conn, "US").unwrap();
        // Brazilian landline +55 41 5555 2672 shares its 10-digit national suffix with the SIM.
        let foreign = "+554155552672";
        let message = group_mms(
            ConversationId::new(),
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, foreign],
            "sim",
        );
        let (roster, is_carrier) = group_roster_for_message(
            &store.conn,
            &message,
            "US",
            &mut conversation_match::OwnAddressCache::new(),
            &all_own,
        )
        .unwrap();
        assert!(is_carrier);
        assert_eq!(roster, Some(format!("{GROUP_SENDER},{foreign}")));

        // Another vault phone owning the foreign number makes the thread unattributable.
        let other_device = crate::DeviceId::new();
        add_own_address(&store.conn, other_device, "sim", foreign);
        let all_own = vault_own_addresses(&store.conn, "US").unwrap();
        let (roster, is_carrier) = group_roster_for_message(
            &store.conn,
            &message,
            "US",
            &mut conversation_match::OwnAddressCache::new(),
            &all_own,
        )
        .unwrap();
        assert!(is_carrier);
        assert_eq!(roster, None);
    }

    #[test]
    fn late_sim_resummarize_skips_group_refresh_when_row_is_already_current() {
        let (_directory, client) = group_test_client("late-sim-resummarize.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        settle_group_prerequisites(&store.conn);
        let conversation = ConversationId::new();
        // Recorded before the SIM address is known: rows are unresolved with no roster key.
        for index in 0..5_i64 {
            let message = group_mms(
                conversation,
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            record_group_message(&store.conn, &message, index + 1);
        }
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((None, 0, true, 5))
        );

        // Learning the SIM address bumps the MMS and group roster generations.
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        while resummarize_stale_group_rosters(&mut store.conn).unwrap() {}
        let roster = format!("{GROUP_SENDER},{GROUP_PEER}");
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((Some(roster.clone()), 2, true, 5))
        );

        // Unresolved messages re-summarize onto rows that already hold the current key.
        // Test-only: any roster aggregate write during the unresolved pass fails the test.
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER test_abort_roster_insert BEFORE INSERT ON conversation_group_rosters BEGIN SELECT RAISE(ABORT, 'redundant group roster refresh'); END;
                 CREATE TRIGGER test_abort_roster_update BEFORE UPDATE ON conversation_group_rosters BEGIN SELECT RAISE(ABORT, 'redundant group roster refresh'); END;",
            )
            .unwrap();
        assert!(resummarize_unresolved(&mut store.conn).unwrap());
        store
            .conn
            .execute_batch(
                "DROP TRIGGER test_abort_roster_insert; DROP TRIGGER test_abort_roster_update;",
            )
            .unwrap();
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((Some(roster), 2, true, 5))
        );
        let unresolved: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM conversation_counterpart_messages WHERE unresolved=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unresolved, 0);
    }

    #[test]
    fn stale_group_roster_reprocess_refreshes_once_after_final_batch() {
        let (_directory, client) = group_test_client("stale-roster-final-batch.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        settle_group_prerequisites(&store.conn);
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        let conversation = ConversationId::new();
        let total = UNRESOLVED_RESUMMARIZE_ROWS + 5;
        for index in 0..total {
            let message = group_mms(
                conversation,
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            record_group_message(&store.conn, &message, index + 1);
        }
        crate::set_meta(&store.conn, "conversation_group_roster_generation", "2").unwrap();

        // The stale batch scan must walk the generation index in order, without a temp sort.
        let plan = {
            let mut statement = store
                .conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT r.message_id,r.conversation_id,m.payload FROM conversation_group_message_rosters r LEFT JOIN messages m ON m.id=r.message_id WHERE r.generation<?1 ORDER BY r.generation,r.conversation_id,r.message_id LIMIT ?2",
                )
                .unwrap();
            statement
                .query_map(params![2_i64, UNRESOLVED_RESUMMARIZE_ROWS], |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(
            plan.contains("conversation_group_message_rosters_gen"),
            "{plan}"
        );
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");

        // The first batch leaves stale rows behind, so the aggregate must not refresh yet.
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER test_abort_premature_refresh BEFORE UPDATE ON conversation_group_rosters BEGIN SELECT RAISE(ABORT, 'premature refresh'); END;",
            )
            .unwrap();
        assert!(resummarize_stale_group_rosters(&mut store.conn).unwrap());
        store
            .conn
            .execute_batch("DROP TRIGGER test_abort_premature_refresh;")
            .unwrap();

        assert!(resummarize_stale_group_rosters(&mut store.conn).unwrap());
        assert!(!stale_group_rosters_pending(&store.conn).unwrap());
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((Some(format!("{GROUP_SENDER},{GROUP_PEER}")), 2, true, total))
        );
    }

    #[test]
    fn multi_batch_stale_reprocess_retains_valid_carrier_group_merge() {
        let (_directory, client) = group_test_client("multi-batch-stale-carrier.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let first = ConversationId::new();
        let second = ConversationId::new();
        let (a, b) = if first.to_string() < second.to_string() {
            (first, second)
        } else {
            (second, first)
        };
        record_carrier_group(&store.conn, device, a, 1);
        record_carrier_group(
            &store.conn,
            device,
            b,
            UNRESOLVED_RESUMMARIZE_ROWS as usize + 5,
        );
        assert!(!converge(&mut store.conn, 512).unwrap());
        assert_eq!(survivor(&store.conn, b).unwrap(), a);

        // An unrelated own address bumps the roster generation, staling every row without
        // invalidating the roster itself.
        add_own_address(&store.conn, crate::DeviceId::new(), "sim-2", "+14155559999");
        while converge(&mut store.conn, 1).unwrap() {
            assert_eq!(survivor(&store.conn, b).unwrap(), a);
        }
        assert_eq!(survivor(&store.conn, b).unwrap(), a);
        assert!(!stale_group_rosters_pending(&store.conn).unwrap());
    }

    #[test]
    fn summarize_group_message_aggregates_incrementally_and_handles_divergence() {
        let (_directory, client) = group_test_client("group-incremental-roster.db");
        let store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        add_own_address(&store.conn, device, "sim", GROUP_SELF);
        settle_group_prerequisites(&store.conn);
        let conversation = ConversationId::new();
        for index in 0..50_i64 {
            let message = group_mms(
                conversation,
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            record_group_message(&store.conn, &message, index + 1);
        }
        assert_eq!(
            group_roster_row(&store.conn, conversation),
            Some((Some(format!("{GROUP_SENDER},{GROUP_PEER}")), 2, true, 50))
        );

        let diverging = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, GROUP_EXTRA],
            "sim",
        );
        record_group_message(&store.conn, &diverging, 51);
        let (roster, _, _, message_count) = group_roster_row(&store.conn, conversation).unwrap();
        assert_eq!(roster, None);
        assert_eq!(message_count, 51);
    }

    #[test]
    fn upgraded_nonempty_backfill_completes_idle_under_independent_writer_lock() {
        let (directory, client) = group_test_client("backfill-idle-lock.db");
        {
            let store = client.lock().unwrap();
            let device = crate::DeviceId::new();
            add_own_address(&store.conn, device, "sim", GROUP_SELF);
            settle_group_prerequisites(&store.conn);
            let message = group_mms(
                ConversationId::new(),
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            insert_message_row(&store.conn, &message);
            crate::set_meta(&store.conn, "conversation_group_rosters_v1", "1").unwrap();
            crate::set_meta(&store.conn, "conversation_group_roster_backfill_done", "0").unwrap();
            crate::set_meta(&store.conn, "conversation_group_roster_cursor", "0").unwrap();
            crate::set_meta(&store.conn, "conversation_merge_dirty", "1").unwrap();
        }
        // budget = 1 exercises the completion boundary on the final backfill unit.
        while client.converge_conversations(1).unwrap() {}

        let path = directory.path().join("backfill-idle-lock.db");
        let key: String = [3u8; 32].iter().map(|byte| format!("{byte:02x}")).collect();
        let observer = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        observer
            .execute_batch(&format!(
                "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
            ))
            .unwrap();
        let locker = rusqlite::Connection::open(&path).unwrap();
        locker
            .execute_batch(&format!(
                "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4; PRAGMA busy_timeout=0; BEGIN IMMEDIATE;"
            ))
            .unwrap();
        let version = data_version(&observer);
        assert!(!client.converge_conversations(8).unwrap());
        locker.execute_batch("ROLLBACK").unwrap();
        assert_eq!(data_version(&observer), version);
    }

    #[test]
    fn non_carrier_roster_rows_survive_generation_bumps() {
        let (_directory, client) = group_test_client("non-carrier-invariant.db");
        let mut store = client.lock().unwrap();
        let device = crate::DeviceId::new();
        settle_group_prerequisites(&store.conn);
        let conversation = ConversationId::new();
        let mut sms = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, GROUP_PEER],
            "sim",
        );
        sms.transport = Transport::Sms;
        sms.mms_context = None;
        let mut rcs = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, GROUP_PEER],
            "sim",
        );
        rcs.transport = Transport::Rcs;
        rcs.mms_context = None;
        let mut capture = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, GROUP_PEER],
            "sim",
        );
        capture.rcs_capture = true;
        record_group_message(&store.conn, &sms, 1);
        record_group_message(&store.conn, &rcs, 2);
        record_group_message(&store.conn, &capture, 3);

        add_own_address(&store.conn, crate::DeviceId::new(), "sim-2", "+14155559999");
        assert!(!stale_group_rosters_pending(&store.conn).unwrap());

        let carrier = group_mms(
            conversation,
            device,
            Direction::Incoming,
            Some(GROUP_SENDER),
            &[GROUP_SELF, GROUP_PEER],
            "sim",
        );
        record_group_message(&store.conn, &carrier, 4);
        add_own_address(&store.conn, crate::DeviceId::new(), "sim-3", "+14155559998");
        assert!(stale_group_rosters_pending(&store.conn).unwrap());

        // Legacy rows written at generation 0 by an older build: an SMS and an undecodable row.
        let legacy_sms_message = {
            let mut legacy = group_mms(
                conversation,
                device,
                Direction::Incoming,
                Some(GROUP_SENDER),
                &[GROUP_SELF, GROUP_PEER],
                "sim",
            );
            legacy.transport = Transport::Sms;
            legacy.mms_context = None;
            legacy
        };
        record_group_message(&store.conn, &legacy_sms_message, 5);
        let legacy_sms_id = legacy_sms_message.record.message_id.to_string();
        let undecodable_id = "undecodable-legacy";
        store
            .conn
            .execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                params![undecodable_id, conversation.to_string(), device.to_string(), 6, "{}"],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_group_message_rosters(message_id,conversation_id,roster_key,is_carrier,generation) VALUES(?,?,NULL,0,0)",
                params![undecodable_id, conversation.to_string()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE conversation_group_message_rosters SET generation=0 WHERE message_id=?",
                [&legacy_sms_id],
            )
            .unwrap();
        crate::set_meta(&store.conn, "conversation_group_roster_generation", "2").unwrap();
        assert!(stale_group_rosters_pending(&store.conn).unwrap());

        assert!(resummarize_stale_group_rosters(&mut store.conn).unwrap());
        let row_of = |message_id: &str| -> (Option<String>, bool, i64) {
            store
                .conn
                .query_row(
                    "SELECT roster_key,is_carrier,generation FROM conversation_group_message_rosters WHERE message_id=?",
                    [message_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap()
        };
        assert_eq!(
            row_of(&legacy_sms_id),
            (None, true, GROUP_ROSTER_INVARIANT_GENERATION)
        );
        assert_eq!(
            row_of(undecodable_id),
            (None, false, GROUP_ROSTER_INVARIANT_GENERATION)
        );
        assert!(!stale_group_rosters_pending(&store.conn).unwrap());
    }

    #[test]
    fn roster_growth_without_classification_change_does_not_dirty_unmerge() {
        let (_directory, client) = group_test_client("roster-update-guard.db");
        let store = client.lock().unwrap();
        settle_group_prerequisites(&store.conn);
        let conversation = ConversationId::new();
        let source = ConversationId::new();
        store
            .conn
            .execute(
                "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
                params![source.to_string(), conversation.to_string()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO conversation_group_rosters(conversation_id,roster_key,member_count,carrier_only,message_count) VALUES(?,?,2,1,1)",
                params![conversation.to_string(), "a,b"],
            )
            .unwrap();
        let dirty_count = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM conversation_unmerge_dirty",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        store
            .conn
            .execute("DELETE FROM conversation_unmerge_dirty", [])
            .unwrap();

        for count in [2_i64, 3] {
            store
                .conn
                .execute(
                    "UPDATE conversation_group_rosters SET message_count=? WHERE conversation_id=?",
                    params![count, conversation.to_string()],
                )
                .unwrap();
        }
        assert_eq!(dirty_count(&store.conn), 0);

        for update in [
            "UPDATE conversation_group_rosters SET roster_key='a,c' WHERE conversation_id=?",
            "UPDATE conversation_group_rosters SET carrier_only=0 WHERE conversation_id=?",
            "UPDATE conversation_group_rosters SET member_count=3 WHERE conversation_id=?",
        ] {
            store
                .conn
                .execute(update, [conversation.to_string()])
                .unwrap();
            assert!(dirty_count(&store.conn) > 0, "{update}");
            store
                .conn
                .execute("DELETE FROM conversation_unmerge_dirty", [])
                .unwrap();
        }
    }

    #[test]
    fn unguarded_roster_update_trigger_is_upgraded_then_idle_reopen_is_read_only() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("roster-trigger-upgrade.db");
        let vault = crate::VaultId::new();
        let device = crate::DeviceId::new();
        let open = || {
            crate::Client::open(
                crate::ClientConfig {
                    database_path: path.clone(),
                    vault_id: vault,
                    device_id: device,
                },
                crate::DatabaseKey::new(&[3; 32]).unwrap(),
            )
            .unwrap()
        };
        {
            // Simulates a database written by a build whose roster update trigger had no guard.
            let client = open();
            let store = client.lock().unwrap();
            settle_group_prerequisites(&store.conn);
            store
                .conn
                .execute_batch(
                    "DROP TRIGGER conversation_unmerge_dirty_group_conversation_group_rosters_update;",
                )
                .unwrap();
            create_group_unmerge_dirty_triggers(
                &store.conn,
                "conversation_group_rosters",
                "conversation_id",
                Some("{r}.roster_key"),
                None,
            )
            .unwrap();
        }
        {
            let client = open();
            let mut store = client.lock().unwrap();
            let sql: String = store
                .conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='conversation_unmerge_dirty_group_conversation_group_rosters_update'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                sql.contains("OLD.roster_key IS NOT NEW.roster_key"),
                "{sql}"
            );
            while converge(&mut store.conn, 8).unwrap() {}
        }

        let client = open();
        let key: String = [3u8; 32].iter().map(|byte| format!("{byte:02x}")).collect();
        let observer = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        observer
            .execute_batch(&format!(
                "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
            ))
            .unwrap();
        let locker = rusqlite::Connection::open(&path).unwrap();
        locker
            .execute_batch(&format!(
                "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4; PRAGMA busy_timeout=0; BEGIN IMMEDIATE;"
            ))
            .unwrap();
        let version = data_version(&observer);
        assert!(!client.converge_conversations(8).unwrap());
        locker.execute_batch("ROLLBACK").unwrap();
        assert_eq!(data_version(&observer), version);

        let mut store = client.lock().unwrap();
        store.conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let settled = converge(&mut store.conn, 8);
        let changes_before = store.conn.total_changes();
        initialize_group_unmerge_dirty(&store.conn).unwrap();
        let changes_after = store.conn.total_changes();
        store.conn.execute_batch("PRAGMA query_only = OFF").unwrap();
        assert!(!settled.unwrap());
        assert_eq!(changes_after, changes_before);
    }

    #[test]
    fn backfill_step_skips_summarized_rows_beyond_batch_limit() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = crate::Client::open(
            crate::ClientConfig {
                database_path: directory.path().join("backfill-skip.db"),
                vault_id: crate::VaultId::new(),
                device_id: crate::DeviceId::new(),
            },
            crate::DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        let mut store = client.lock().unwrap();
        let summarized = BACKFILL_ROWS + 20;
        for index in 0..summarized {
            let id = format!("summarized-{index}");
            store
                .conn
                .execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                    params![id, "summarized-conversation", "device", index, "{}"],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_counterpart_messages(message_id,conversation_id) VALUES(?,?)",
                    params![id, "summarized-conversation"],
                )
                .unwrap();
        }
        let unsummarized = BACKFILL_ROWS + 5;
        for index in 0..unsummarized {
            store
                .conn
                .execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen) VALUES(?,?,?,?,?,0)",
                    params![format!("message-{index}"), format!("conversation-{index}"), "device", summarized + index, "{}"],
                )
                .unwrap();
        }
        let has_group_count = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM conversation_counterparts WHERE carrier_only=0 AND has_group=1",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };

        assert!(backfill_step(&mut store.conn).unwrap());
        assert_eq!(has_group_count(&store.conn), BACKFILL_ROWS);
        assert!(backfill_step(&mut store.conn).unwrap());
        assert_eq!(has_group_count(&store.conn), unsummarized);
    }
}
