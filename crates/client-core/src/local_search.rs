use crate::conversation_nicknames::winner_sql;
use crate::networks::payload::NetworkAccountStatus;
use crate::networks::store::{
    NetworkMessageView, NetworkWindowAnchor, is_network_conversation, network_message_window,
};
use crate::{
    Client, ConversationId, Error, MESSAGE_IDS_SELECT, Message, MessageId, Store, message_row,
    messages_from_rows, parse,
};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write;

pub const DEFAULT_SEARCH_LIMIT: usize = 6;
pub const MAX_SEARCH_LIMIT: usize = 50;
pub const MAX_SEARCH_QUERY_CHARS: usize = 128;
pub const HISTORY_WINDOW_LIMIT: usize = 50;
pub const HISTORY_REFRESH_LIMIT: usize = 150;
const INDEX_BATCH_LIMIT: usize = 100;
const SEARCH_BACKFILL_PAGE_SQL: &str = "SELECT local_order,id,conversation_id,payload,sort_at_ms FROM messages WHERE local_order>? AND local_order<=? ORDER BY local_order LIMIT ?";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    All,
    Conversation,
    Message,
    Contact,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSearchRequest {
    pub query: String,
    pub kind: Option<SearchKind>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalSearchHit {
    Conversation {
        conversation_id: String,
        title: String,
        subtitle: String,
    },
    Message {
        conversation_id: String,
        message_id: String,
        title: String,
        snippet: String,
        timestamp: String,
    },
    Contact {
        book_id: String,
        contact_id: String,
        title: String,
        subtitle: String,
        phones: Vec<String>,
        phone_count: u32,
        organization: Option<String>,
        book_label: Option<String>,
        photo_attachment_id: Option<String>,
        match_field: Option<String>,
        match_snippet: Option<String>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchIndexState {
    Ready,
    Indexing,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHasMore {
    pub conversation: bool,
    pub message: bool,
    pub contact: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSearchPage {
    pub query: String,
    pub items: Vec<LocalSearchHit>,
    pub next_cursor: Option<String>,
    pub index_state: SearchIndexState,
    pub has_more: SearchHasMore,
    /// Network conversations that the items belong to (hits of carrier conversations add nothing).
    pub network_sources: Vec<NetworkConversationSource>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchIndexProgress {
    pub index_state: SearchIndexState,
    pub processed: usize,
    pub remaining: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageWindowRequest {
    Around {
        conversation_id: String,
        message_id: String,
    },
    Older {
        conversation_id: String,
        message_id: String,
    },
    Newer {
        conversation_id: String,
        message_id: String,
    },
    Refresh {
        conversation_id: String,
        message_ids: Vec<String>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageWindow {
    pub conversation_id: String,
    pub messages: Vec<Message>,
    /// Messages of a network conversation (its `messages` stays empty).
    pub network_messages: Vec<NetworkMessageView>,
    pub has_older: bool,
    pub has_newer: bool,
}

/// The network conversation a hit belongs to. Carrier conversations have no entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkConversationSource {
    pub conversation_id: String,
    pub network: String,
    pub account_id: String,
    pub account_state: Option<NetworkAccountStatus>,
    pub account_label: Option<String>,
}

impl Client {
    pub fn search_local(&self, request: LocalSearchRequest) -> Result<LocalSearchPage, Error> {
        self.search_local_with_networks(request, true)
    }

    pub fn search_local_with_networks(
        &self,
        request: LocalSearchRequest,
        include_networks: bool,
    ) -> Result<LocalSearchPage, Error> {
        let mut store = self.lock()?;
        let resolution_refresh_incomplete = crate::contact_resolution::refresh(&mut store.conn)?;
        search(
            &store,
            request,
            resolution_refresh_incomplete,
            include_networks,
        )
    }
    /// The only standalone indexing operation; it indexes at most 100 rows.
    pub fn advance_search_index(
        &self,
        budget_rows: Option<usize>,
    ) -> Result<SearchIndexProgress, Error> {
        let budget = budget_rows.unwrap_or(INDEX_BATCH_LIMIT);
        if !(1..=INDEX_BATCH_LIMIT).contains(&budget) {
            return Err(Error::InvalidRequest("search index batch size"));
        }
        let mut store = self.lock()?;
        if store.keys.is_empty() {
            return Err(Error::KeysUnavailable);
        }
        let tx = crate::immediate_tx(&mut store.conn)?;
        let highwater = metadata_i64(&tx, "search_backfill_highwater")?;
        let watermark = metadata_i64(&tx, "search_backfill_watermark")?;
        let rows = tx
            .prepare(SEARCH_BACKFILL_PAGE_SQL)?
            .query_map(params![watermark, highwater, budget as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut inserted = 0_i64;
        for (order, id, conversation_id, payload, timestamp) in &rows {
            let already_indexed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_search_fts WHERE rowid=?)",
                [order],
                |row| row.get(0),
            )?;
            if already_indexed {
                continue;
            }
            // Legacy rows can contain malformed canonical JSON. Preserve the row while
            // indexing it as empty so one bad payload cannot block the backfill watermark.
            let payload = serde_json::from_str(payload).unwrap_or(Value::Null);
            tx.execute("INSERT INTO local_search_fts(rowid,kind,target_id,conversation_id,title,body,timestamp) VALUES(?,?,?,?,?,?,?)", params![order, "message", id, conversation_id, payload.get("subject").and_then(Value::as_str).unwrap_or(""), payload.get("body").and_then(Value::as_str).unwrap_or(""), timestamp])?;
            inserted += 1;
        }
        let mut next_watermark = rows.last().map(|row| row.0).unwrap_or(highwater);
        // `search_remaining` is initialized with the backfill high-water mark and subsequently
        // maintained from the bounded page. Counting the tail on every page turns a 100k-row
        // backfill into quadratic work. A deleted tail produces an empty page, which advances the
        // watermark to high-water and settles the count at zero.
        let remaining = if next_watermark == highwater {
            0
        } else {
            metadata_i64(&tx, "search_remaining")?.saturating_sub(rows.len() as i64)
        };
        if remaining == 0 {
            next_watermark = highwater;
        }
        if next_watermark != watermark {
            set_metadata_i64(&tx, "search_backfill_watermark", next_watermark)?;
        }
        if metadata_i64(&tx, "search_remaining")? != remaining {
            set_metadata_i64(&tx, "search_remaining", remaining)?;
        }
        if inserted > 0 {
            tx.execute(
                "UPDATE metadata SET v=CAST(v AS INTEGER)+1 WHERE k='search_generation'",
                [],
            )?;
        }
        tx.commit()?;
        Ok(SearchIndexProgress {
            index_state: if remaining == 0 {
                SearchIndexState::Ready
            } else {
                SearchIndexState::Indexing
            },
            processed: rows.len(),
            remaining: usize::try_from(remaining).map_err(|_| Error::Database)?,
        })
    }
    pub fn load_message_window(
        &self,
        request: MessageWindowRequest,
    ) -> Result<MessageWindow, Error> {
        let store = self.lock()?;
        message_window(&store, request)
    }
}

fn search(
    store: &Store,
    request: LocalSearchRequest,
    resolution_refresh_incomplete: bool,
    include_networks: bool,
) -> Result<LocalSearchPage, Error> {
    if store.keys.is_empty() {
        return Err(Error::KeysUnavailable);
    }
    let query = request.query.trim();
    let limit = request.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
    if query.chars().count() > MAX_SEARCH_QUERY_CHARS || !(1..=MAX_SEARCH_LIMIT).contains(&limit) {
        return Err(Error::InvalidRequest("search request"));
    }
    let kind = request.kind.unwrap_or(SearchKind::All);
    let generation = if include_networks {
        effective_search_generation(&store.conn)?
    } else {
        search_generation(&store.conn)?
    };
    let cursor = match request.cursor.as_deref() {
        Some(cursor) => Some(
            (if include_networks {
                Some(cursor)
            } else {
                cursor.strip_prefix("carrier:")
            })
            .and_then(decode_cursor)
            .filter(|value| {
                value.query == query && value.kind == kind && value.generation == generation
            })
            .ok_or(Error::InvalidRequest("search cursor"))?,
        ),
        None => None,
    };
    if cursor.is_some() && kind == SearchKind::All {
        return Err(Error::InvalidRequest("search cursor"));
    }
    let (index_state, _) = index_progress(&store.conn)?;
    if query.is_empty() {
        return Ok(LocalSearchPage {
            query: String::new(),
            items: vec![],
            network_sources: vec![],
            next_cursor: None,
            index_state,
            has_more: SearchHasMore {
                conversation: false,
                message: false,
                contact: false,
            },
        });
    }
    let mut items = Vec::new();
    let mut next_key = None;
    let mut has_more = SearchHasMore {
        conversation: false,
        message: false,
        contact: false,
    };
    if matches!(kind, SearchKind::All | SearchKind::Message) {
        let hits = message_hits(store, query, limit + 1, cursor.as_ref(), include_networks)?;
        has_more.message = hits.len() > limit;
        for (hit, key) in hits.into_iter().take(limit) {
            next_key = Some(key);
            items.push(hit);
        }
    }
    if matches!(kind, SearchKind::All | SearchKind::Conversation) {
        let hits = conversation_hits(
            store,
            query,
            limit + 1,
            cursor.as_ref(),
            resolution_refresh_incomplete,
            include_networks,
        )?;
        has_more.conversation = hits.len() > limit;
        for (hit, key) in hits.into_iter().take(limit) {
            next_key = Some(key);
            items.push(hit);
        }
    }
    if matches!(kind, SearchKind::All | SearchKind::Contact) {
        let hits = contact_hits(store, query, limit + 1, cursor.as_ref())?;
        has_more.contact = hits.len() > limit;
        for (hit, key) in hits.into_iter().take(limit) {
            next_key = Some(key);
            items.push(hit);
        }
    }
    let next_cursor = if kind == SearchKind::All || !has_more_for(kind, &has_more) {
        None
    } else {
        next_key.map(|key| {
            let cursor = encode_cursor(query, kind, generation, &key);
            if include_networks {
                cursor
            } else {
                format!("carrier:{cursor}")
            }
        })
    };
    let network_sources = if include_networks {
        network_sources(store, &items)?
    } else {
        Vec::new()
    };
    Ok(LocalSearchPage {
        query: query.to_owned(),
        items,
        network_sources,
        next_cursor,
        index_state,
        has_more,
    })
}

/// The network source of every hit's conversation that is a network conversation, once each.
fn network_sources(
    store: &Store,
    items: &[LocalSearchHit],
) -> Result<Vec<NetworkConversationSource>, Error> {
    let mut sources = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let conversation_id = match item {
            LocalSearchHit::Conversation {
                conversation_id, ..
            }
            | LocalSearchHit::Message {
                conversation_id, ..
            } => conversation_id,
            LocalSearchHit::Contact { .. } => continue,
        };
        if !seen.insert(conversation_id.clone()) {
            continue;
        }
        let source = store
            .conn
            .query_row(
                "SELECT network,account_id FROM network_conversations WHERE conversation_id=?",
                [conversation_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((network, account_id)) = source {
            let account = crate::networks::store::account_for(&store.conn, &network, &account_id)?;
            sources.push(NetworkConversationSource {
                conversation_id: conversation_id.clone(),
                network,
                account_id,
                account_state: account.as_ref().map(|account| account.state),
                account_label: account
                    .map(|account| account.display_name)
                    .filter(|name| !name.is_empty()),
            });
        }
    }
    Ok(sources)
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchCursor {
    query: String,
    kind: SearchKind,
    generation: i64,
    key: String,
}

fn kind_name(kind: SearchKind) -> &'static str {
    match kind {
        SearchKind::All => "all",
        SearchKind::Conversation => "conversation",
        SearchKind::Message => "message",
        SearchKind::Contact => "contact",
    }
}
fn parse_kind(value: &str) -> Option<SearchKind> {
    match value {
        "all" => Some(SearchKind::All),
        "conversation" => Some(SearchKind::Conversation),
        "message" => Some(SearchKind::Message),
        "contact" => Some(SearchKind::Contact),
        _ => None,
    }
}
fn hex(value: &str) -> String {
    let mut output = String::with_capacity(value.len() * 2);
    for byte in value.bytes() {
        write!(&mut output, "{byte:02x}").expect("string write");
    }
    output
}
fn unhex(value: &str) -> Option<String> {
    // Reject non-hex bytes before slicing: byte offsets can split a multibyte character.
    if !value.len().is_multiple_of(2) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = (0..value.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}
fn encode_cursor(query: &str, kind: SearchKind, generation: i64, key: &str) -> String {
    format!(
        "{}:{}:{}:{}",
        hex(query),
        kind_name(kind),
        generation,
        hex(key)
    )
}
fn decode_cursor(cursor: &str) -> Option<SearchCursor> {
    let mut fields = cursor.split(':');
    let query = unhex(fields.next()?)?;
    let kind = parse_kind(fields.next()?)?;
    let generation = fields.next()?.parse().ok()?;
    let key = unhex(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    Some(SearchCursor {
        query,
        kind,
        generation,
        key,
    })
}
fn has_more_for(kind: SearchKind, more: &SearchHasMore) -> bool {
    match kind {
        SearchKind::Conversation => more.conversation,
        SearchKind::Message => more.message,
        SearchKind::Contact => more.contact,
        SearchKind::All => false,
    }
}
fn metadata_i64(conn: &rusqlite::Connection, key: &str) -> Result<i64, Error> {
    let value: String = conn
        .query_row("SELECT v FROM metadata WHERE k=?", [key], |row| row.get(0))
        .optional()?
        .ok_or(Error::Database)?;
    value.parse().map_err(|_| Error::Database)
}

fn set_metadata_i64(conn: &rusqlite::Connection, key: &str, value: i64) -> Result<(), Error> {
    if conn.execute(
        "UPDATE metadata SET v=? WHERE k=?",
        params![value.to_string(), key],
    )? != 1
    {
        return Err(Error::Database);
    }
    Ok(())
}

/// The generation a search cursor is bound to. Network conversation titles and sort times are
/// not indexed, so a rename or reorder changes this digest: an older cursor is then refused as
/// stale instead of paging from a position that no longer exists.
fn effective_search_generation(conn: &rusqlite::Connection) -> Result<i64, Error> {
    use std::hash::{Hash, Hasher};
    let mut statement = conn.prepare(
        "SELECT conversation_id,title,updated_at_ms,network,account_id FROM network_conversations ORDER BY conversation_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for row in rows {
        row?.hash(&mut hasher);
    }
    Ok(search_generation(conn)?.wrapping_add(hasher.finish() as i64))
}

pub(crate) fn search_generation(conn: &rusqlite::Connection) -> Result<i64, Error> {
    metadata_i64(conn, "search_generation")
}

fn message_hits(
    store: &Store,
    query: &str,
    limit: usize,
    cursor: Option<&SearchCursor>,
    include_networks: bool,
) -> Result<Vec<(LocalSearchHit, String)>, Error> {
    let literal = query
        .split_whitespace()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    if literal.is_empty() {
        return Ok(vec![]);
    }
    let (score, timestamp, source, local_order, id) = cursor
        .map(|value| parse_message_cursor(&value.key))
        .transpose()?
        .unwrap_or((f64::NEG_INFINITY, i64::MAX, -1, i64::MAX, String::new()));
    store
        .conn
        .prepare(MESSAGE_HITS_SQL)?
        .query_map(
            params![
                literal,
                score,
                timestamp,
                source,
                local_order,
                id,
                limit as i64,
                include_networks
            ],
            |row| {
                let message_id: String = row.get(0)?;
                let timestamp: i64 = row.get(4)?;
                let source: i64 = row.get(5)?;
                let local_order: i64 = row.get(6)?;
                let score: f64 = row.get(7)?;
                let title: String = row.get(2)?;
                Ok((
                    LocalSearchHit::Message {
                        message_id: message_id.clone(),
                        conversation_id: row.get(1)?,
                        title: if title.is_empty() {
                            "Message".into()
                        } else {
                            title
                        },
                        snippet: row.get::<_, String>(3)?.chars().take(160).collect(),
                        timestamp: timestamp.to_string(),
                    },
                    format!(
                        "{:016x}|{timestamp}|{source}|{local_order}|{message_id}",
                        score.to_bits()
                    ),
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}
/// Carrier messages (source 0) and network messages (source 1) share one ranked stream. Network
/// rows carry negative FTS rowids (`-local_order`), so the two joins never match each other's rows.
const MESSAGE_HITS_SQL: &str = "WITH scores AS (SELECT rowid,bm25(local_search_fts) AS score FROM local_search_fts WHERE local_search_fts MATCH ?1 LIMIT -1),
 candidates AS (
  SELECT m.id AS message_id,m.effective_conversation_id AS conversation_id,COALESCE(json_extract(m.payload,'$.subject'),'') AS title,COALESCE(json_extract(m.payload,'$.body'),'') AS body,m.sort_at_ms AS sort_at_ms,m.local_order AS local_order,s.score AS score,0 AS source
  FROM scores s JOIN messages m INDEXED BY messages_search_metadata ON m.local_order=s.rowid
  WHERE NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id=m.id AND x.state='confirmed') AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id)
  UNION ALL
  SELECT n.message_id,n.conversation_id,COALESCE(n.sender_name,''),n.body,n.sent_at_ms,n.local_order,s.score,1
  FROM scores s JOIN network_messages n ON n.local_order=-s.rowid
  WHERE n.deleted=0 AND ?8
 ),
 page AS MATERIALIZED (
  SELECT * FROM candidates c
  WHERE (c.score>?2 OR (c.score=?2 AND (c.sort_at_ms<?3 OR (c.sort_at_ms=?3 AND (c.source>?4 OR (c.source=?4 AND (c.local_order<?5 OR (c.local_order=?5 AND c.message_id>?6))))))))
  ORDER BY c.score,c.sort_at_ms DESC,c.source,c.local_order DESC,c.message_id LIMIT ?7
 )
 SELECT page.message_id,page.conversation_id,page.title,page.body,page.sort_at_ms,page.source,page.local_order,page.score FROM page ORDER BY page.score,page.sort_at_ms DESC,page.source,page.local_order DESC,page.message_id";
fn parse_message_cursor(value: &str) -> Result<(f64, i64, i64, i64, String), Error> {
    let mut fields = value.splitn(5, '|');
    let score = fields
        .next()
        .and_then(|value| u64::from_str_radix(value, 16).ok())
        .map(f64::from_bits);
    let timestamp: Option<i64> = fields.next().and_then(|value| value.parse().ok());
    let source: Option<i64> = fields.next().and_then(|value| value.parse().ok());
    let local_order: Option<i64> = fields.next().and_then(|value| value.parse().ok());
    let id = fields
        .next()
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    match (score, timestamp, source, local_order, id) {
        (Some(score), Some(timestamp), Some(source), Some(local_order), Some(id))
            if score.is_finite() && matches!(source, 0 | 1) =>
        {
            Ok((score, timestamp, source, local_order, id))
        }
        _ => Err(Error::InvalidRequest("search cursor")),
    }
}
fn phone_query_digits(query: &str) -> Option<String> {
    let digits = query
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    (digits.len() >= 2
        && query.chars().all(|character| {
            character.is_ascii_digit() || matches!(character, '+' | ' ' | '(' | ')' | '.' | '-')
        }))
    .then_some(digits)
}

fn text_rank(text: &str, query: &str) -> Option<usize> {
    let text = text.to_lowercase();
    let query = query.to_lowercase();
    if text.starts_with(&query) {
        Some(0)
    } else if text.contains(&query) {
        Some(1)
    } else {
        None
    }
}

fn conversation_hits(
    store: &Store,
    query: &str,
    limit: usize,
    cursor: Option<&SearchCursor>,
    resolution_refresh_incomplete: bool,
    include_networks: bool,
) -> Result<Vec<(LocalSearchHit, String)>, Error> {
    let phone_digits = phone_query_digits(query);
    let mut statement = store.conn.prepare(&format!(
        "SELECT x.cid,x.address,{},{},COALESCE((SELECT MAX(m.sort_at_ms) FROM messages m WHERE m.effective_conversation_id=x.cid AND NOT EXISTS (SELECT 1 FROM send_cancellations c WHERE c.message_id=m.id AND c.state='confirmed') AND NOT EXISTS (SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id)),0),EXISTS (SELECT 1 FROM messages m WHERE m.effective_conversation_id=x.cid AND NOT EXISTS (SELECT 1 FROM send_cancellations c WHERE c.message_id=m.id AND c.state='confirmed') AND NOT EXISTS (SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id)),EXISTS (SELECT 1 FROM messages m WHERE m.effective_conversation_id=x.cid) FROM (SELECT a.address,COALESCE(merge.target_id,a.conversation_id) AS cid FROM addresses a LEFT JOIN conversation_merges merge ON merge.source_id=a.conversation_id) x",
        winner_sql("x.cid"),
        group_name_sql("x.cid"),
    ))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, bool>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let resolver = (!resolution_refresh_incomplete)
        .then(|| crate::contact_resolution::display_resolver(&store.conn))
        .transpose()?;
    let mut matches = std::collections::BTreeMap::<String, (usize, i64, String, String)>::new();
    let mut addressed_cids = std::collections::HashSet::<String>::new();
    for (conversation_id, address, nickname, group_name, latest, has_visible, has_messages) in rows
    {
        addressed_cids.insert(conversation_id.clone());
        // A conversation whose messages are all cancelled must not match by its names.
        let names = if has_visible || !has_messages {
            ConversationNames::new(nickname, group_name)
        } else {
            ConversationNames::default()
        };
        let resolution = resolver
            .as_ref()
            .map(|resolver| resolver.resolve(&address, None))
            .transpose()?;
        let candidate_rank = resolution
            .as_ref()
            .into_iter()
            .flat_map(|resolution| resolution.candidate_display_names.iter())
            .filter_map(|name| text_rank(name, query))
            .min();
        let address_rank = text_rank(&address, query).or_else(|| {
            phone_digits.as_ref().and_then(|digits| {
                address
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
                    .contains(digits)
                    .then_some(2)
            })
        });
        let Some(rank) = candidate_rank
            .into_iter()
            .chain(address_rank)
            .chain(names.best_rank(query))
            .min()
        else {
            continue;
        };
        let original_title = resolution
            .and_then(|resolution| resolution.chosen_display_name)
            .unwrap_or_else(|| address.clone());
        let original_subtitle = if original_title == address {
            String::new()
        } else {
            address
        };
        // The original name is the shared group name when there is one, else the resolved title.
        let original_name = names
            .group_name
            .clone()
            .unwrap_or_else(|| original_title.clone());
        let (title, subtitle) = match names.display_name() {
            Some(name) if name != original_name.as_str() => (name.to_owned(), original_name),
            Some(name) => (name.to_owned(), original_subtitle),
            None => (original_title, original_subtitle),
        };
        keep_best_match(
            &mut matches,
            conversation_id,
            (rank, latest, title, subtitle),
        );
    }
    // Carrier groups (RCS and nicknamed MMS) have no address row; they are found by their names.
    let mut carrier_groups = store.conn.prepare(&format!(
        "WITH group_candidates AS (
           SELECT COALESCE(merge.target_id,g.conversation_id) AS cid FROM conversation_group_meta g LEFT JOIN conversation_merges merge ON merge.source_id=g.conversation_id
           UNION
           SELECT COALESCE(merge.target_id,n.conversation_id) AS cid FROM conversation_nicknames n LEFT JOIN conversation_merges merge ON merge.source_id=n.conversation_id WHERE n.nickname IS NOT NULL
         )
         SELECT c.cid,{},{},COALESCE((SELECT MAX(m.sort_at_ms) FROM messages m WHERE m.effective_conversation_id=c.cid AND NOT EXISTS (SELECT 1 FROM send_cancellations x WHERE x.message_id=m.id AND x.state='confirmed') AND NOT EXISTS (SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id)),0)
         FROM group_candidates c
         WHERE NOT EXISTS (SELECT 1 FROM network_conversations nc WHERE nc.conversation_id=c.cid)
            AND EXISTS (
              SELECT 1 FROM messages m
              WHERE m.effective_conversation_id = c.cid
                AND NOT EXISTS (
                  SELECT 1 FROM send_cancellations x
                  WHERE x.message_id = m.id AND x.state = 'confirmed'
                )
                AND NOT EXISTS (SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id = m.id)
            )",
        winner_sql("c.cid"),
        group_name_sql("c.cid"),
    ))?;
    let carrier_rows = carrier_groups
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (conversation_id, nickname, group_name, latest) in carrier_rows {
        if addressed_cids.contains(&conversation_id) {
            continue;
        }
        let names = ConversationNames::new(nickname, group_name);
        let (Some(rank), Some(title)) = (
            names.best_rank(query),
            names.display_name().map(str::to_owned),
        ) else {
            continue;
        };
        let subtitle = match (names.nickname.as_deref(), names.group_name.as_deref()) {
            (Some(nickname), Some(group)) if nickname != group => group.to_owned(),
            _ => String::new(),
        };
        keep_best_match(
            &mut matches,
            conversation_id,
            (rank, latest, title, subtitle),
        );
    }
    let mut network = store.conn.prepare(&format!(
        "SELECT c.conversation_id,c.title,c.network,COALESCE((SELECT MAX(m.sent_at_ms) FROM network_messages m WHERE m.conversation_id=c.conversation_id),c.updated_at_ms),{},{} FROM network_conversations c WHERE ?1",
        winner_sql("c.conversation_id"),
        group_name_sql("c.conversation_id"),
    ))?;
    let network_rows = network
        .query_map([include_networks], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (conversation_id, title, network, latest, nickname, group_name) in network_rows {
        let names = ConversationNames::new(nickname, group_name);
        let Some(rank) = text_rank(&title, query)
            .into_iter()
            .chain(names.best_rank(query))
            .min()
        else {
            continue;
        };
        let title = names.display_name().map(str::to_owned).unwrap_or(title);
        matches
            .entry(conversation_id)
            .or_insert((rank, latest, title, network));
    }
    let mut matches = matches.into_iter().collect::<Vec<_>>();
    matches.sort_by(|left, right| {
        (left.1.0, std::cmp::Reverse(left.1.1), &left.0).cmp(&(
            right.1.0,
            std::cmp::Reverse(right.1.1),
            &right.0,
        ))
    });
    let after = cursor.map(|cursor| cursor.key.as_str());
    let mut seen_after = after.is_none();
    let mut output = Vec::new();
    for (conversation_id, (_, _, title, subtitle)) in matches {
        if !seen_after {
            seen_after = after == Some(conversation_id.as_str());
            continue;
        }
        let key = conversation_id.clone();
        output.push((
            LocalSearchHit::Conversation {
                conversation_id,
                title,
                subtitle,
            },
            key,
        ));
        if output.len() == limit {
            break;
        }
    }
    Ok(output)
}

/// A conversation's personal nickname and shared group name. Both are searched and title hits.
#[derive(Default)]
struct ConversationNames {
    nickname: Option<String>,
    group_name: Option<String>,
}

impl ConversationNames {
    /// Blank names are absent. Callers pass the columns read by the conversation search queries.
    fn new(nickname: Option<String>, group_name: Option<String>) -> Self {
        let present = |name: String| (!name.trim().is_empty()).then_some(name);
        Self {
            nickname: nickname.and_then(present),
            group_name: group_name.and_then(present),
        }
    }

    /// The title precedence: personal nickname, then shared group name.
    fn display_name(&self) -> Option<&str> {
        self.nickname.as_deref().or(self.group_name.as_deref())
    }

    fn best_rank(&self, query: &str) -> Option<usize> {
        [self.nickname.as_deref(), self.group_name.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|name| text_rank(name, query))
            .min()
    }
}

/// The shared group name of the conversation `id`, as a scalar subquery.
fn group_name_sql(id: &str) -> String {
    format!("(SELECT g.name FROM conversation_group_meta g WHERE g.conversation_id={id})")
}

/// Keeps the best candidate per conversation: lowest rank, then newest, then smallest title.
fn keep_best_match(
    matches: &mut std::collections::BTreeMap<String, (usize, i64, String, String)>,
    conversation_id: String,
    candidate: (usize, i64, String, String),
) {
    matches
        .entry(conversation_id)
        .and_modify(|current| {
            if (candidate.0, std::cmp::Reverse(candidate.1), &candidate.2)
                < (current.0, std::cmp::Reverse(current.1), &current.2)
            {
                *current = candidate.clone();
            }
        })
        .or_insert(candidate);
}

fn display_name(contact: &Value) -> Option<String> {
    let scalar = |key| {
        contact
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    scalar("display_name")
        .map(str::to_owned)
        .or_else(|| {
            let name = contact.get("name")?;
            let parts = ["given", "family"]
                .into_iter()
                .filter_map(|key| name.get(key).and_then(Value::as_str))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join(" "))
        })
        .or_else(|| scalar("nickname").map(str::to_owned))
        .or_else(|| scalar("organization").map(str::to_owned))
        .or_else(|| first_contact_value(contact, "phones"))
        .or_else(|| first_contact_value(contact, "emails"))
}

fn first_contact_value(contact: &Value, field: &str) -> Option<String> {
    contact
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("value").and_then(Value::as_str).map(str::trim))
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

struct ContactMatch {
    rank: usize,
    field: Option<&'static str>,
    snippet: String,
}

fn contact_match(contact: &Value, query: &str) -> Option<ContactMatch> {
    let computed_display_name = display_name(contact);
    let name_match = computed_display_name
        .as_deref()
        .into_iter()
        .chain(
            contact
                .get("name")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|name| name.values())
                .filter_map(Value::as_str),
        )
        .filter_map(|value| text_rank(value, query))
        .min();
    let phone_match = phone_query_digits(query).and_then(|digits| {
        contact
            .get("phones")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("value").and_then(Value::as_str))
            .any(|value| {
                value
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
                    .contains(&digits)
            })
            .then_some(2)
    });
    let primary_match = name_match.into_iter().chain(phone_match).min();
    let metadata_match = contact_metadata(contact)
        .into_iter()
        .filter_map(|(field, value)| text_rank(&value, query).map(|rank| (rank + 10, field, value)))
        .min_by_key(|(rank, _, _)| *rank)
        .map(|(rank, field, value)| ContactMatch {
            rank,
            field: Some(field),
            snippet: contextual_snippet(&value, query),
        });
    primary_match
        .map(|rank| ContactMatch {
            rank,
            field: None,
            snippet: String::new(),
        })
        .into_iter()
        .chain(metadata_match)
        .min_by_key(|matched| matched.rank)
}

fn contact_metadata(contact: &Value) -> Vec<(&'static str, String)> {
    let mut fields = [
        ("Nickname", "nickname"),
        ("Organization", "organization"),
        ("Title", "title"),
        ("Notes", "notes"),
    ]
    .into_iter()
    .filter_map(|(field, key)| {
        contact
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| (field, value.to_owned()))
    })
    .collect::<Vec<_>>();
    for (field, key) in [("Phone", "phones"), ("Email", "emails")] {
        fields.extend(
            contact
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("value").and_then(Value::as_str))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| (field, value.to_owned())),
        );
    }
    fields.extend(
        contact
            .get("addresses")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|address| {
                [
                    "value",
                    "street",
                    "po_box",
                    "neighborhood",
                    "sub_locality",
                    "city",
                    "sub_administrative_area",
                    "state",
                    "postal_code",
                    "country",
                    "iso_country_code",
                ]
                .into_iter()
                .filter_map(move |key| address.get(key).and_then(Value::as_str))
            })
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| ("Address", value.to_owned())),
    );
    if let Some(birthday) = birthday_values(contact) {
        fields.extend(birthday.into_iter().map(|value| ("Birthday", value)));
    }
    fields
}

fn birthday_values(contact: &Value) -> Option<Vec<String>> {
    let birthday = contact.get("birthday")?.as_object()?;
    let month = birthday.get("month")?.as_u64()?;
    let day = birthday.get("day")?.as_u64()?;
    let month_day = format!("{month:02}-{day:02}");
    let values = birthday
        .get("year")
        .and_then(Value::as_u64)
        .map(|year| vec![format!("{year:04}-{month_day}"), month_day.clone()])
        .unwrap_or_else(|| vec![month_day]);
    Some(values)
}

fn contextual_snippet(value: &str, query: &str) -> String {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower_value = value.to_lowercase();
    let mut source_indices = Vec::new();
    for (source_index, character) in value.chars().enumerate() {
        source_indices.extend(std::iter::repeat_n(
            source_index,
            character.to_lowercase().count(),
        ));
    }
    let lower_query = query.to_lowercase();
    let match_start = lower_value
        .find(&lower_query)
        .and_then(|index| {
            lower_value
                .char_indices()
                .zip(source_indices)
                .find(|((offset, _), _)| *offset == index)
                .map(|(_, source_index)| source_index)
        })
        .unwrap_or(0);
    let characters = value.chars().collect::<Vec<_>>();
    let start = match_start.saturating_sub(20);
    let end = (start + 60).min(characters.len());
    let mut snippet = characters[start..end].iter().collect::<String>();
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < characters.len() {
        snippet.push('…');
    }
    snippet
}

fn contact_hits(
    store: &Store,
    query: &str,
    limit: usize,
    cursor: Option<&SearchCursor>,
) -> Result<Vec<(LocalSearchHit, String)>, Error> {
    let visible_book_ids = crate::contacts::visible_book_ids(&store.conn)?;
    let mut statement = store.conn.prepare(
        "SELECT c.book_id,c.id,c.body,b.owner_device_id,b.state,b.body FROM contacts c JOIN contact_books b ON b.id=c.book_id \
         WHERE b.forgotten=0 AND c.deleted_at IS NULL ORDER BY c.book_id,c.id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut matches = Vec::new();
    let mut book_labels = HashMap::new();
    for (book_id, contact_id, contact_body, _owner, _state, book_body) in rows {
        if !visible_book_ids.contains(&book_id) {
            continue;
        }
        let Ok(contact) = serde_json::from_str::<Value>(&contact_body) else {
            continue;
        };
        let Some(matched) = contact_match(&contact, query) else {
            continue;
        };
        let book_label = book_labels
            .entry(book_id.clone())
            .or_insert_with(|| {
                let book = serde_json::from_str::<Value>(&book_body).unwrap_or(Value::Null);
                book.get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
            .clone();
        let mut phones = contact
            .get("phones")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|phone| phone.get("value").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let phone_count = u32::try_from(phones.len()).unwrap_or(u32::MAX);
        if matched.rank == 2
            && let Some(digits) = phone_query_digits(query)
            && let Some(index) = phones.iter().position(|phone| {
                phone
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
                    .contains(&digits)
            })
            && index >= 3
        {
            let matched_phone = phones.remove(index);
            phones.insert(0, matched_phone);
        }
        phones.truncate(3);
        let organization = contact
            .get("organization")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let photo_attachment_id = contact
            .get("photo")
            .and_then(|photo| photo.get("attachment_id").or(Some(photo)))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let match_field = matched.field.map(str::to_owned);
        let match_snippet = matched.field.map(|_| matched.snippet.clone());
        let mut subtitle_parts = Vec::new();
        if let Some(label) = book_label.as_deref() {
            subtitle_parts.push(label);
        }
        if let Some(field) = matched.field {
            subtitle_parts.push(field);
            subtitle_parts.push(&matched.snippet);
        } else if let Some(phone) = phones.first() {
            subtitle_parts.push(phone);
        }
        let subtitle = subtitle_parts.join(" · ");
        let key = format!("{book_id}\0{contact_id}");
        matches.push((
            matched.rank,
            key,
            LocalSearchHit::Contact {
                book_id,
                contact_id,
                title: display_name(&contact).unwrap_or_default(),
                subtitle,
                phones,
                phone_count,
                organization,
                book_label,
                photo_attachment_id,
                match_field,
                match_snippet,
            },
        ));
    }
    matches.sort_by(|left, right| (left.0, &left.1).cmp(&(right.0, &right.1)));
    let after = cursor.map(|cursor| cursor.key.as_str());
    let mut seen_after = after.is_none();
    let mut output = Vec::new();
    for (_, key, hit) in matches {
        if !seen_after {
            seen_after = after == Some(key.as_str());
            continue;
        }
        output.push((hit, key));
        if output.len() == limit {
            break;
        }
    }
    Ok(output)
}

fn index_progress(conn: &rusqlite::Connection) -> Result<(SearchIndexState, usize), Error> {
    let remaining =
        usize::try_from(metadata_i64(conn, "search_remaining")?).map_err(|_| Error::Database)?;
    Ok((
        if remaining == 0 {
            SearchIndexState::Ready
        } else {
            SearchIndexState::Indexing
        },
        remaining,
    ))
}

fn message_window(store: &Store, request: MessageWindowRequest) -> Result<MessageWindow, Error> {
    if store.keys.is_empty() {
        return Err(Error::KeysUnavailable);
    }
    let conversation = match &request {
        MessageWindowRequest::Around {
            conversation_id, ..
        }
        | MessageWindowRequest::Older {
            conversation_id, ..
        }
        | MessageWindowRequest::Newer {
            conversation_id, ..
        }
        | MessageWindowRequest::Refresh {
            conversation_id, ..
        } => conversation_id,
    };
    let network_conversation = match conversation.parse::<ConversationId>() {
        Ok(conversation) => {
            is_network_conversation(&store.conn, conversation)?.then_some(conversation)
        }
        Err(_) => None,
    };
    if let Some(conversation) = network_conversation {
        return network_message_window_for(store, conversation, request);
    }
    if let MessageWindowRequest::Refresh {
        conversation_id,
        mut message_ids,
    } = request
    {
        if message_ids.len() > HISTORY_REFRESH_LIMIT {
            return Err(Error::InvalidRequest("history refresh size"));
        }
        message_ids.sort();
        message_ids.dedup();
        let ids = if message_ids.is_empty() {
            Vec::new()
        } else {
            let placeholders = std::iter::repeat_n("?", message_ids.len())
                .collect::<Vec<_>>()
                .join(",");
            let not_suppressed = crate::duplicate_suppression::not_suppressed_sql("messages.id");
            let sql = format!(
                "SELECT id FROM messages WHERE effective_conversation_id=? AND id IN ({placeholders}) AND {not_suppressed} ORDER BY sort_at_ms,local_order,id"
            );
            let values = std::iter::once(conversation_id.as_str())
                .chain(message_ids.iter().map(String::as_str));
            store
                .conn
                .prepare(&sql)?
                .query_map(rusqlite::params_from_iter(values), |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let messages = load_messages(store, &conversation_id, &ids)?;
        let (has_older, has_newer) = message_edge_flags(store, &conversation_id, &ids)?;
        return Ok(MessageWindow {
            conversation_id,
            messages,
            network_messages: Vec::new(),
            has_older,
            has_newer,
        });
    }
    let (conversation_id, message_id, direction) = match request {
        MessageWindowRequest::Around {
            conversation_id,
            message_id,
        } => (conversation_id, message_id, "around"),
        MessageWindowRequest::Older {
            conversation_id,
            message_id,
        } => (conversation_id, message_id, "older"),
        MessageWindowRequest::Newer {
            conversation_id,
            message_id,
        } => (conversation_id, message_id, "newer"),
        MessageWindowRequest::Refresh { .. } => unreachable!(),
    };
    let (sort_at_ms, local_order): (i64, i64) = store
        .conn
        .query_row(
            "SELECT sort_at_ms,local_order FROM messages WHERE id=? AND effective_conversation_id=?",
            params![message_id, conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let (where_clause, order, take) = match direction {
        "older" => (
            "(sort_at_ms<?2 OR (sort_at_ms=?2 AND local_order<?3))",
            "sort_at_ms DESC,local_order DESC",
            HISTORY_WINDOW_LIMIT,
        ),
        "newer" => (
            "(sort_at_ms>?2 OR (sort_at_ms=?2 AND local_order>?3))",
            "sort_at_ms ASC,local_order ASC",
            HISTORY_WINDOW_LIMIT,
        ),
        _ => (
            "(sort_at_ms<?2 OR (sort_at_ms=?2 AND local_order<=?3))",
            "sort_at_ms DESC,local_order DESC",
            HISTORY_WINDOW_LIMIT / 2 + 1,
        ),
    };
    let not_suppressed = crate::duplicate_suppression::not_suppressed_sql("messages.id");
    let sql = format!(
        "SELECT id FROM messages WHERE effective_conversation_id=? AND {where_clause} AND {not_suppressed} ORDER BY {order} LIMIT {take}"
    );
    let mut ids = store
        .conn
        .prepare(&sql)?
        .query_map(params![conversation_id, sort_at_ms, local_order], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if direction == "older" || direction == "around" {
        ids.reverse();
    }
    if direction == "around" {
        let not_suppressed = crate::duplicate_suppression::not_suppressed_sql("messages.id");
        let newer = store.conn.prepare(&format!("SELECT id FROM messages WHERE effective_conversation_id=?1 AND (sort_at_ms>?2 OR (sort_at_ms=?2 AND local_order>?3)) AND {not_suppressed} ORDER BY sort_at_ms,local_order LIMIT ?4"))?.query_map(params![conversation_id, sort_at_ms, local_order, (HISTORY_WINDOW_LIMIT - ids.len()) as i64], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        ids.extend(newer);
    }
    let messages = load_messages(store, &conversation_id, &ids)?;
    let (has_older, has_newer) = message_edge_flags(store, &conversation_id, &ids)?;
    Ok(MessageWindow {
        conversation_id,
        messages,
        network_messages: Vec::new(),
        has_older,
        has_newer,
    })
}
fn message_edge_flags(
    store: &Store,
    conversation_id: &str,
    ordered_ids: &[String],
) -> Result<(bool, bool), Error> {
    let edge_exists = |id: &str, newer: bool| -> Result<bool, Error> {
        let comparator = if newer { ">" } else { "<" };
        let not_suppressed = crate::duplicate_suppression::not_suppressed_sql("candidate.id");
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM messages candidate JOIN messages anchor ON anchor.id=? AND anchor.effective_conversation_id=? WHERE candidate.effective_conversation_id=? AND (candidate.sort_at_ms {comparator} anchor.sort_at_ms OR (candidate.sort_at_ms=anchor.sort_at_ms AND candidate.local_order {comparator} anchor.local_order)) AND {not_suppressed})"
        );
        Ok(store
            .conn
            .query_row(&sql, params![id, conversation_id, conversation_id], |row| {
                row.get(0)
            })?)
    };
    let has_older = ordered_ids
        .first()
        .map(|id| edge_exists(id, false))
        .transpose()?
        .unwrap_or(false);
    let has_newer = ordered_ids
        .last()
        .map(|id| edge_exists(id, true))
        .transpose()?
        .unwrap_or(false);
    Ok((has_older, has_newer))
}

/// The window's messages in window order: one statement reads the rows, and one batched lookup
/// resolves their "Send again" markers. Missing rows are a database error, as before.
fn load_messages(
    store: &Store,
    conversation_id: &str,
    ids: &[String],
) -> Result<Vec<Message>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let json = serde_json::to_string(ids).map_err(|_| Error::Database)?;
    let rows = store
        .conn
        .prepare(MESSAGE_IDS_SELECT)?
        .query_map(params![conversation_id, json], message_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut by_id: HashMap<MessageId, Message> = messages_from_rows(&store.conn, rows)?
        .into_iter()
        .map(|message| (message.payload.record.message_id, message))
        .collect();
    let mut messages = ids
        .iter()
        .map(|id| {
            let id = parse::<MessageId>(id)?;
            by_id.remove(&id).ok_or(Error::Database)
        })
        .collect::<Result<Vec<_>, _>>()?;
    store.project_reactions_all(&mut messages)?;
    Ok(messages)
}

/// The network branch of `load_message_window`: the same anchors as the carrier window, read from
/// the network message table.
fn network_message_window_for(
    store: &Store,
    conversation: ConversationId,
    request: MessageWindowRequest,
) -> Result<MessageWindow, Error> {
    let parse_message = |id: &str| {
        id.parse::<MessageId>()
            .map_err(|_| Error::InvalidRequest("message id"))
    };
    let anchor = match request {
        MessageWindowRequest::Around { message_id, .. } => {
            NetworkWindowAnchor::Around(parse_message(&message_id)?)
        }
        MessageWindowRequest::Older { message_id, .. } => {
            NetworkWindowAnchor::Older(parse_message(&message_id)?)
        }
        MessageWindowRequest::Newer { message_id, .. } => {
            NetworkWindowAnchor::Newer(parse_message(&message_id)?)
        }
        MessageWindowRequest::Refresh { message_ids, .. } => {
            if message_ids.len() > HISTORY_REFRESH_LIMIT {
                return Err(Error::InvalidRequest("history refresh size"));
            }
            NetworkWindowAnchor::Refresh(
                message_ids
                    .iter()
                    .map(|id| parse_message(id))
                    .collect::<Result<_, _>>()?,
            )
        }
    };
    let window = network_message_window(&store.conn, conversation, anchor)?;
    Ok(MessageWindow {
        conversation_id: conversation.to_string(),
        messages: Vec::new(),
        network_messages: window.messages,
        has_older: window.has_older,
        has_newer: window.has_newer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientConfig, DatabaseKey, DeviceId, VaultId};
    use peppy_crypto::{KeyProfile, VaultCheckHeader, create_vault_check_header, derive_root_key};
    use rusqlite::ffi;
    use std::{
        ffi::c_void,
        os::raw::c_int,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    struct ProgressCounter {
        database: *mut ffi::sqlite3,
        steps: Arc<AtomicUsize>,
    }

    impl ProgressCounter {
        fn install(conn: &rusqlite::Connection) -> Self {
            let steps = Arc::new(AtomicUsize::new(0));
            let database = unsafe { conn.handle() };
            unsafe {
                ffi::sqlite3_progress_handler(
                    database,
                    1,
                    Some(count_progress_steps),
                    Arc::as_ptr(&steps) as *mut c_void,
                );
            }
            Self { database, steps }
        }

        fn steps(&self) -> usize {
            self.steps.load(Ordering::Relaxed)
        }
    }

    impl Drop for ProgressCounter {
        fn drop(&mut self) {
            unsafe {
                ffi::sqlite3_progress_handler(self.database, 0, None, std::ptr::null_mut());
            }
        }
    }

    unsafe extern "C" fn count_progress_steps(context: *mut c_void) -> c_int {
        unsafe { (&*(context as *const AtomicUsize)).fetch_add(1, Ordering::Relaxed) };
        0
    }

    #[derive(Debug, PartialEq, Eq)]
    struct SearchAdoptionSnapshot {
        source_rows: Vec<(i64, String, String, String, i64)>,
        fts_rowids: Vec<i64>,
        needle_rowids: Vec<i64>,
        token_two_rowids: Vec<i64>,
        generation: i64,
        watermark: i64,
        highwater: i64,
        remaining: i64,
    }

    fn search_adoption_snapshot(conn: &rusqlite::Connection) -> SearchAdoptionSnapshot {
        let source_rows = conn
            .prepare("SELECT local_order,id,conversation_id,payload,sort_at_ms FROM messages ORDER BY local_order")
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let fts_rowids = conn
            .prepare("SELECT rowid FROM local_search_fts ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let matching_rowids = |query| {
            conn.prepare(
                "SELECT rowid FROM local_search_fts WHERE local_search_fts MATCH ? ORDER BY rowid",
            )
            .unwrap()
            .query_map([query], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };

        SearchAdoptionSnapshot {
            source_rows,
            fts_rowids,
            needle_rowids: matching_rowids("needle"),
            token_two_rowids: matching_rowids("token2"),
            generation: metadata_i64(conn, "search_generation").unwrap(),
            watermark: metadata_i64(conn, "search_backfill_watermark").unwrap(),
            highwater: metadata_i64(conn, "search_backfill_highwater").unwrap(),
            remaining: metadata_i64(conn, "search_remaining").unwrap(),
        }
    }

    fn unlocked_client(
        path: std::path::PathBuf,
        vault_id: VaultId,
        device_id: DeviceId,
        profile: &KeyProfile,
        header: &VaultCheckHeader,
    ) -> Client {
        let client = Client::open(
            ClientConfig {
                database_path: path,
                vault_id,
                device_id,
            },
            DatabaseKey::new(&[91; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(profile, header, "search-test-passphrase")
            .unwrap();
        client
    }

    #[test]
    fn upgraded_backfill_advances_source_watermark_and_invalidates_cursors() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("backfill.db");
        let vault_id = VaultId::new();
        let device_id = DeviceId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("search-test-passphrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        {
            let store = client.lock().unwrap();
            store.conn.execute_batch(
                "DROP TRIGGER messages_search_insert;
                 DROP TRIGGER messages_search_update;
                 DROP TRIGGER messages_search_delete;
                 DROP TRIGGER contacts_search_insert;
                 DROP TRIGGER contacts_search_update;
                 DROP TRIGGER contacts_search_delete;
                 DROP TRIGGER contact_books_search_insert;
                 DROP TRIGGER contact_books_search_update;
                 DROP TRIGGER contact_books_search_delete;
                 DROP TRIGGER contact_address_search_insert;
                 DROP TRIGGER contact_address_search_update;
                 DROP TRIGGER contact_address_search_delete;
                 DROP TRIGGER addresses_search_insert;
                 DROP TRIGGER addresses_search_update;
                 DROP TRIGGER addresses_search_delete;
                  DROP INDEX messages_search_metadata;
                  DROP TRIGGER network_messages_search_insert;
                  DROP TRIGGER network_messages_search_update;
                  DROP TRIGGER network_messages_search_delete;
                  DROP TABLE local_search_fts;
                   DROP TABLE rcs_mapping_proofs;
                   DROP TABLE rcs_conversation_mappings;
                   DROP TABLE rcs_send_ledger;
                    DROP TABLE rcs_link_status_projection;
                    DROP TABLE rcs_link_eligibility_projection;
                    DROP TABLE rcs_capability_published;
                   DROP TABLE rcs_provider_detectors;
                   DROP TABLE rcs_message_identities;
                   DROP TABLE rcs_message_status;
                   DROP TABLE rcs_lane_ownership;
                   DROP TABLE rcs_conversation_metadata;
                   ALTER TABLE attempts DROP COLUMN finalized_transport;
                   DELETE FROM metadata WHERE k IN ('search_remaining','search_generation','search_backfill_highwater','search_backfill_watermark','search_backfill_counter_contract_v1');
                 UPDATE schema_meta SET version=34;",
            ).unwrap();
            let mut insert = store.conn.prepare(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,?,0,?)",
            ).unwrap();
            for number in 0..205_i64 {
                insert
                    .execute(params![
                        format!("message-{number:03}"),
                        "conversation",
                        "source",
                        number,
                        serde_json::json!({"body": format!("needle {number}")}).to_string(),
                        number,
                    ])
                    .unwrap();
            }
        }
        drop(client);

        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "UPDATE messages SET payload=? WHERE id='message-000'",
                    [serde_json::json!({"body":"needle rewritten"}).to_string()],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "UPDATE messages SET payload=? WHERE id='message-001'",
                    [serde_json::json!({"body":"needle second"}).to_string()],
                )
                .unwrap();
        }
        assert!(
            client
                .search_local(LocalSearchRequest {
                    query: "rewritten".into(),
                    kind: Some(SearchKind::Message),
                    cursor: None,
                    limit: Some(6),
                })
                .unwrap()
                .items
                .len()
                == 1
        );
        assert!(
            client
                .search_local(LocalSearchRequest {
                    query: "0".into(),
                    kind: Some(SearchKind::Message),
                    cursor: None,
                    limit: Some(6),
                })
                .unwrap()
                .items
                .is_empty()
        );
        let first_page = client
            .search_local(LocalSearchRequest {
                query: "needle".into(),
                kind: Some(SearchKind::Message),
                cursor: None,
                limit: Some(1),
            })
            .unwrap();
        let old_cursor = first_page.next_cursor.unwrap();
        drop(client);

        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        let first = client.advance_search_index(Some(100)).unwrap();
        assert_eq!((first.processed, first.remaining), (100, 105));
        assert!(matches!(
            client.search_local(LocalSearchRequest {
                query: "needle".into(),
                kind: Some(SearchKind::Message),
                cursor: Some(old_cursor),
                limit: Some(1),
            }),
            Err(Error::InvalidRequest("search cursor"))
        ));
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute("DELETE FROM messages WHERE id='message-150'", [])
                .unwrap();
            assert_eq!(metadata_i64(&store.conn, "search_remaining").unwrap(), 104);
        }
        drop(client);
        let client = unlocked_client(path, vault_id, device_id, &profile, &header);
        let second = client.advance_search_index(Some(100)).unwrap();
        assert_eq!((second.processed, second.remaining), (100, 4));
        let third = client.advance_search_index(Some(100)).unwrap();
        assert_eq!(
            (third.processed, third.remaining, third.index_state),
            (4, 0, SearchIndexState::Ready)
        );
        let ready_again = client.advance_search_index(Some(100)).unwrap();
        assert_eq!((ready_again.processed, ready_again.remaining), (0, 0));
    }

    #[test]
    fn old_schema_52_counter_is_repaired_once_without_resetting_backfill_state() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("old-52-backfill.db");
        let vault_id = VaultId::new();
        let device_id = DeviceId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("search-test-passphrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        {
            let store = client.lock().unwrap();
            for number in 1..=5 {
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,?,0,?)",
                    params![format!("old-{number}"), "conversation", "source", number, format!(r#"{{"body":"needle token{number}"}}"#), number],
                ).unwrap();
            }
            store
                .conn
                .execute_batch(
                    "DELETE FROM metadata WHERE k='search_backfill_counter_contract_v1';
                 DROP TRIGGER messages_search_delete;
                 CREATE TRIGGER messages_search_delete AFTER DELETE ON messages BEGIN
                   DELETE FROM local_search_fts WHERE rowid=old.local_order;
                   UPDATE metadata SET v=CAST(v AS INTEGER)+1 WHERE k='search_generation';
                 END;
                 UPDATE metadata SET v='5' WHERE k='search_backfill_highwater';
                 UPDATE metadata SET v='1' WHERE k='search_backfill_watermark';
                 UPDATE metadata SET v='4' WHERE k='search_remaining';",
                )
                .unwrap();
            store
                .conn
                .execute("DELETE FROM messages WHERE id='old-3'", [])
                .unwrap();
            assert_eq!(metadata_i64(&store.conn, "search_remaining").unwrap(), 4);
        }
        let (before_adoption, old_schema_version) = {
            let store = client.lock().unwrap();
            (
                search_adoption_snapshot(&store.conn),
                store
                    .conn
                    .query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
            )
        };
        assert_eq!(before_adoption.needle_rowids, vec![1, 2, 4, 5]);
        assert_eq!(before_adoption.token_two_rowids, vec![2]);
        drop(client);

        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        let (after_adoption, adopted_trigger, adopted_schema_version) = {
            let store = client.lock().unwrap();
            let version: i64 = store
                .conn
                .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, crate::SCHEMA_VERSION);
            let after_adoption = search_adoption_snapshot(&store.conn);
            assert_eq!(after_adoption.source_rows, before_adoption.source_rows);
            assert_eq!(after_adoption.fts_rowids, before_adoption.fts_rowids);
            assert_eq!(after_adoption.needle_rowids, before_adoption.needle_rowids);
            assert_eq!(
                after_adoption.token_two_rowids,
                before_adoption.token_two_rowids
            );
            assert_eq!(after_adoption.generation, before_adoption.generation);
            assert_eq!(after_adoption.watermark, before_adoption.watermark);
            assert_eq!(after_adoption.highwater, before_adoption.highwater);
            assert_eq!(after_adoption.remaining, 3);
            assert_eq!(
                store
                    .conn
                    .query_row(
                        "SELECT v FROM metadata WHERE k='search_backfill_counter_contract_v1'",
                        [],
                        |row| row.get::<_, String>(0)
                    )
                    .unwrap(),
                "1"
            );
            (
                after_adoption,
                store.conn.query_row("SELECT sql FROM sqlite_master WHERE type='trigger' AND name='messages_search_delete'", [], |row| row.get::<_, String>(0)).unwrap(),
                store.conn.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0)).unwrap(),
            )
        };
        drop(client);
        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        let repeated_adoption_schema_version = {
            let store = client.lock().unwrap();
            assert_eq!(search_adoption_snapshot(&store.conn), after_adoption);
            assert_eq!(
                store.conn.query_row("SELECT sql FROM sqlite_master WHERE type='trigger' AND name='messages_search_delete'", [], |row| row.get::<_, String>(0)).unwrap(),
                adopted_trigger
            );
            store
                .conn
                .query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(
            adopted_schema_version - old_schema_version,
            repeated_adoption_schema_version - adopted_schema_version + 2,
            "repeated adoption replaced the delete trigger"
        );
        assert_eq!(client.advance_search_index(Some(1)).unwrap().remaining, 2);
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute("DELETE FROM messages WHERE id='old-1'", [])
                .unwrap();
            assert_eq!(metadata_i64(&store.conn, "search_remaining").unwrap(), 2);
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES('after-highwater','conversation','source',6,?,0,6)",
                [r#"{"body":"needle"}"#],
            ).unwrap();
            store
                .conn
                .execute("DELETE FROM messages WHERE id='after-highwater'", [])
                .unwrap();
            assert_eq!(metadata_i64(&store.conn, "search_remaining").unwrap(), 2);
            store
                .conn
                .execute("DELETE FROM messages WHERE id='old-5'", [])
                .unwrap();
            assert_eq!(metadata_i64(&store.conn, "search_remaining").unwrap(), 1);
        }
        drop(client);
        let client = unlocked_client(path.clone(), vault_id, device_id, &profile, &header);
        let complete = client.advance_search_index(Some(100)).unwrap();
        assert_eq!(
            (complete.processed, complete.remaining, complete.index_state),
            (1, 0, SearchIndexState::Ready)
        );
        assert_eq!(
            metadata_i64(&client.lock().unwrap().conn, "search_backfill_watermark").unwrap(),
            5
        );
        drop(client);

        let client = unlocked_client(path, vault_id, device_id, &profile, &header);
        let store = client.lock().unwrap();
        assert_eq!(
            store.conn.query_row("SELECT sql FROM sqlite_master WHERE type='trigger' AND name='messages_search_delete'", [], |row| row.get::<_, String>(0)).unwrap(),
            adopted_trigger
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT v FROM metadata WHERE k='search_backfill_counter_contract_v1'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "1"
        );
        assert_eq!(
            search_adoption_snapshot(&store.conn),
            SearchAdoptionSnapshot {
                source_rows: vec![
                    (
                        2,
                        "old-2".into(),
                        "conversation".into(),
                        r#"{"body":"needle token2"}"#.into(),
                        2
                    ),
                    (
                        4,
                        "old-4".into(),
                        "conversation".into(),
                        r#"{"body":"needle token4"}"#.into(),
                        4
                    ),
                ],
                fts_rowids: vec![2, 4],
                needle_rowids: vec![2, 4],
                token_two_rowids: vec![2],
                generation: after_adoption.generation + 4,
                watermark: 5,
                highwater: 5,
                remaining: 0,
            }
        );
    }

    #[test]
    fn budget_one_backfill_does_bounded_work_with_a_large_remaining_tail() {
        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("search-test-passphrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = unlocked_client(
            directory.path().join("large-backfill.db"),
            vault_id,
            DeviceId::new(),
            &profile,
            &header,
        );
        {
            let mut store = client.lock().unwrap();
            store
                .conn
                .execute_batch(
                    "DROP TRIGGER messages_search_insert;
                 DROP TRIGGER messages_search_update;
                 DROP TRIGGER messages_search_delete;",
                )
                .unwrap();
            let transaction = store.conn.transaction().unwrap();
            let mut insert = transaction.prepare(
                "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,?,0,?)",
            ).unwrap();
            for number in 0..100_000_i64 {
                insert
                    .execute(params![
                        format!("large-{number}"),
                        "conversation",
                        "source",
                        number,
                        r#"{"body":"needle"}"#,
                        number,
                    ])
                    .unwrap();
            }
            drop(insert);
            transaction.commit().unwrap();
            store.conn.execute(
                "UPDATE metadata SET v='100000' WHERE k IN ('search_backfill_highwater','search_remaining')",
                [],
            ).unwrap();
            let progress = ProgressCounter::install(&store.conn);
            drop(store);
            let page = client.advance_search_index(Some(1)).unwrap();
            assert_eq!((page.processed, page.remaining), (1, 99_999));
            let steps = progress.steps();
            assert!(
                steps > 0,
                "progress handler did not observe production SQL work"
            );
            eprintln!("budget-one backfill used {steps} VM steps");
            assert!(steps <= 1_000, "budget-one backfill used {steps} VM steps");
        }
    }

    #[test]
    fn corrupt_search_metadata_fails_closed() {
        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("search-test-passphrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = unlocked_client(
            directory.path().join("metadata.db"),
            vault_id,
            DeviceId::new(),
            &profile,
            &header,
        );
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE metadata SET v='not-a-number' WHERE k='search_generation'",
                [],
            )
            .unwrap();
        assert!(matches!(
            client.search_local(LocalSearchRequest {
                query: "needle".into(),
                kind: Some(SearchKind::Message),
                cursor: None,
                limit: Some(1),
            }),
            Err(Error::Database)
        ));
    }

    #[test]
    fn all_core_search_entrypoints_reject_locked_keys() {
        let directory = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("search-test-passphrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = unlocked_client(
            directory.path().join("locked-search.db"),
            vault_id,
            DeviceId::new(),
            &profile,
            &header,
        );
        client.lock().unwrap().keys.clear();

        assert!(matches!(
            client.search_local(LocalSearchRequest {
                query: "needle".into(),
                kind: Some(SearchKind::Message),
                cursor: None,
                limit: Some(1),
            }),
            Err(Error::KeysUnavailable)
        ));
        assert!(matches!(
            client.advance_search_index(Some(1)),
            Err(Error::KeysUnavailable)
        ));
        assert!(matches!(
            client.load_message_window(MessageWindowRequest::Around {
                conversation_id: "conversation".into(),
                message_id: "message".into(),
            }),
            Err(Error::KeysUnavailable)
        ));
    }

    #[test]
    fn suppressed_duplicates_are_hidden_from_windows_and_edge_flags() {
        use crate::reaction_tests::{Fixture, seed_message};
        use crate::{Direction, Transport};
        let fixture = Fixture::new();
        let client = &fixture.client;
        let conversation = ConversationId::new();
        let ids: Vec<String> = (1..=8)
            .map(|sort| {
                let message = seed_message(
                    &fixture,
                    Transport::Sms,
                    Direction::Incoming,
                    "body",
                    conversation,
                );
                fixture.execute(&format!(
                    "UPDATE messages SET sort_at_ms={sort} WHERE id='{message}'"
                ));
                message.to_string()
            })
            .collect();
        let (edge_oldest, middle, edge_newest) = (&ids[0], &ids[3], &ids[7]);
        for hidden in [edge_oldest, middle, edge_newest] {
            fixture.execute(&format!(
                "INSERT INTO suppressed_duplicate_messages(message_id,canonical_message_id,effective_conversation_id) VALUES('{hidden}','canonical','{conversation}')"
            ));
        }
        let visible = |window: &MessageWindow| -> Vec<String> {
            window
                .messages
                .iter()
                .map(|m| m.payload.record.message_id.to_string())
                .collect()
        };
        let expected = |indexes: &[usize]| -> Vec<String> {
            indexes.iter().map(|i| ids[*i].clone()).collect()
        };
        let conversation_id = conversation.to_string();

        // Refresh with every id: suppressed rows vanish, and edge flags ignore hidden neighbours.
        let refresh = client
            .load_message_window(MessageWindowRequest::Refresh {
                conversation_id: conversation_id.clone(),
                message_ids: ids.clone(),
            })
            .unwrap();
        assert_eq!(visible(&refresh), expected(&[1, 2, 4, 5, 6]));
        assert!(!refresh.has_older);
        assert!(!refresh.has_newer);

        // Refresh whose oldest visible row has a visible older neighbour reports it.
        let refresh = client
            .load_message_window(MessageWindowRequest::Refresh {
                conversation_id: conversation_id.clone(),
                message_ids: vec![ids[2].clone(), ids[4].clone()],
            })
            .unwrap();
        assert_eq!(visible(&refresh), expected(&[2, 4]));
        assert!(refresh.has_older);
        assert!(refresh.has_newer);

        // Around the middle row skips the suppressed middle and both hidden edges.
        let around = client
            .load_message_window(MessageWindowRequest::Around {
                conversation_id: conversation_id.clone(),
                message_id: ids[4].clone(),
            })
            .unwrap();
        assert_eq!(visible(&around), expected(&[1, 2, 4, 5, 6]));
        assert!(!around.has_older);
        assert!(!around.has_newer);

        // Older from the row after the hidden middle returns only visible rows before it.
        let older = client
            .load_message_window(MessageWindowRequest::Older {
                conversation_id: conversation_id.clone(),
                message_id: ids[5].clone(),
            })
            .unwrap();
        assert_eq!(visible(&older), expected(&[1, 2, 4]));
        assert!(!older.has_older);
        assert!(older.has_newer);

        // Newer from the row before the hidden middle returns only visible rows after it.
        let newer = client
            .load_message_window(MessageWindowRequest::Newer {
                conversation_id: conversation_id.clone(),
                message_id: ids[1].clone(),
            })
            .unwrap();
        assert_eq!(visible(&newer), expected(&[2, 4, 5, 6]));
        assert!(newer.has_older);
        assert!(!newer.has_newer);
    }

    const NICKNAME_WRITER: &str = "00000000-0000-4000-8000-0000000000aa";

    fn nickname_test_client(directory: &tempfile::TempDir) -> Client {
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("search-test-passphrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        unlocked_client(
            directory.path().join("nicknames.db"),
            vault_id,
            DeviceId::new(),
            &profile,
            &header,
        )
    }

    fn add_address(conn: &rusqlite::Connection, conversation_id: &str, address: &str) {
        conn.execute(
            "INSERT INTO addresses(address,conversation_id) VALUES(?,?)",
            params![address, conversation_id],
        )
        .unwrap();
    }

    fn add_group_name(conn: &rusqlite::Connection, conversation_id: &str, name: &str) {
        conn.execute(
            "INSERT INTO conversation_group_meta(conversation_id,name,name_logical_revision,name_writer_device_id,members_logical_revision,members_writer_device_id,member_revision,observed_at_ms,source) VALUES(?,?,1,?,1,?,1,1000,'rcs')",
            params![conversation_id, name, NICKNAME_WRITER, NICKNAME_WRITER],
        )
        .unwrap();
    }

    /// Writes a nickname event; `None` is a clear tombstone.
    fn set_nickname_row(
        conn: &rusqlite::Connection,
        conversation_id: &str,
        nickname: Option<&str>,
        revision: i64,
    ) {
        conn.execute(
            "INSERT OR REPLACE INTO conversation_nicknames(conversation_id,nickname,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(?,?,?,?,?,1)",
            params![conversation_id, nickname, revision, NICKNAME_WRITER, NICKNAME_WRITER],
        )
        .unwrap();
    }

    fn add_network_conversation(conn: &rusqlite::Connection, conversation_id: &str, title: &str) {
        conn.execute(
            "INSERT INTO network_conversations(conversation_id,network,account_id,producer_device_id,remote_ref,kind,title,participants_json,ephemeral_timer_s,updated_at_ms,producer_sequence,authorized_by_cursor) VALUES(?,'signal','acct',?,'remote','group',?,'[]',NULL,1,1,1)",
            params![conversation_id, NICKNAME_WRITER, title],
        )
        .unwrap();
    }

    fn search_conversations(client: &Client, query: &str) -> Vec<(String, String, String)> {
        client
            .search_local(LocalSearchRequest {
                query: query.into(),
                kind: Some(SearchKind::Conversation),
                cursor: None,
                limit: Some(10),
            })
            .unwrap()
            .items
            .into_iter()
            .map(|hit| match hit {
                LocalSearchHit::Conversation {
                    conversation_id,
                    title,
                    subtitle,
                } => (conversation_id, title, subtitle),
                other => panic!("unexpected hit {other:?}"),
            })
            .collect()
    }

    #[test]
    fn nicknames_title_hits_and_original_names_still_find_them() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let direct = ConversationId::new().to_string();
        let group = ConversationId::new().to_string();
        let network = ConversationId::new().to_string();
        {
            let store = client.lock().unwrap();
            add_address(&store.conn, &direct, "+14155550101");
            add_address(&store.conn, &group, "+14155550201");
            add_address(&store.conn, &group, "+14155550202");
            add_group_name(&store.conn, &group, "Weekend Plans");
            add_network_conversation(&store.conn, &network, "Signal Book Club");
            set_nickname_row(&store.conn, &direct, Some("Mom Cell"), 1);
            set_nickname_row(&store.conn, &group, Some("Beach Crew"), 1);
            set_nickname_row(&store.conn, &network, Some("Book Friends"), 1);
        }

        assert_eq!(
            search_conversations(&client, "Mom"),
            vec![(direct.clone(), "Mom Cell".into(), "+14155550101".into())]
        );
        assert_eq!(
            search_conversations(&client, "Beach"),
            vec![(group.clone(), "Beach Crew".into(), "Weekend Plans".into())]
        );
        assert_eq!(
            search_conversations(&client, "Book"),
            vec![(network.clone(), "Book Friends".into(), "signal".into())]
        );
        // The original names still find the nicknamed conversations and title them by nickname.
        assert_eq!(
            search_conversations(&client, "+14155550101"),
            vec![(direct.clone(), "Mom Cell".into(), "+14155550101".into())]
        );
        assert_eq!(
            search_conversations(&client, "Weekend"),
            vec![(group.clone(), "Beach Crew".into(), "Weekend Plans".into())]
        );
        assert_eq!(
            search_conversations(&client, "Signal"),
            vec![(network.clone(), "Book Friends".into(), "signal".into())]
        );
    }

    #[test]
    fn shared_group_name_finds_group_without_nickname() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let group = ConversationId::new().to_string();
        {
            let store = client.lock().unwrap();
            add_address(&store.conn, &group, "+14155550301");
            add_address(&store.conn, &group, "+14155550302");
            add_group_name(&store.conn, &group, "Football Club");
        }

        assert_eq!(
            search_conversations(&client, "Football"),
            vec![(group, "Football Club".into(), String::new())]
        );
    }

    #[test]
    fn clearing_a_nickname_stops_matching_it_and_restores_the_original_title() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let direct = ConversationId::new().to_string();
        {
            let store = client.lock().unwrap();
            add_address(&store.conn, &direct, "+14155550401");
            set_nickname_row(&store.conn, &direct, Some("Old Nick"), 1);
        }
        assert_eq!(search_conversations(&client, "Old Nick").len(), 1);

        {
            let store = client.lock().unwrap();
            set_nickname_row(&store.conn, &direct, None, 2);
        }
        assert!(search_conversations(&client, "Old Nick").is_empty());
        assert_eq!(
            search_conversations(&client, "+14155550401"),
            vec![(direct, "+14155550401".into(), String::new())]
        );
    }

    /// A message row that makes the conversation exist for nickname writes. No address row is made.
    /// Returns the new message's id.
    fn add_message(
        conn: &rusqlite::Connection,
        conversation_id: ConversationId,
        sort_at_ms: i64,
    ) -> String {
        let message_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO messages(id,conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,'{}',0,?)",
            params![
                message_id,
                conversation_id.to_string(),
                DeviceId::new().to_string(),
                1,
                sort_at_ms
            ],
        )
        .unwrap();
        message_id
    }

    /// Applies a shared group metadata event through the group metadata path, as sync does.
    fn apply_group_metadata(
        client: &Client,
        conversation_id: ConversationId,
        name: &str,
        name_revision: u64,
    ) {
        let writer: DeviceId = NICKNAME_WRITER.parse().unwrap();
        let metadata = crate::group_metadata::ConversationGroupMetadata {
            conversation_id,
            name: Some(name.to_owned()),
            name_logical_revision: name_revision,
            name_writer_device_id: NICKNAME_WRITER.into(),
            members: vec!["+14155550301".into(), "+14155550302".into()],
            members_logical_revision: 1,
            members_writer_device_id: NICKNAME_WRITER.into(),
            member_revision: 1,
            observed_at_ms: 1_000,
            writer_device_id: NICKNAME_WRITER.into(),
            link: None,
        };
        let store = client.lock().unwrap();
        assert!(crate::group_metadata::apply(&store.conn, &metadata, writer, 1).unwrap());
    }

    #[test]
    fn carrier_rcs_group_is_found_by_shared_name_and_nickname_without_addresses() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let group = ConversationId::new();
        {
            let store = client.lock().unwrap();
            add_message(&store.conn, group, 1_000);
        }
        apply_group_metadata(&client, group, "Football Club", 1);
        assert_eq!(
            search_conversations(&client, "Football"),
            vec![(group.to_string(), "Football Club".into(), String::new())]
        );

        client
            .set_conversation_nickname(group, Some("Beach Crew".into()))
            .unwrap();
        assert_eq!(
            search_conversations(&client, "Beach"),
            vec![(
                group.to_string(),
                "Beach Crew".into(),
                "Football Club".into()
            )]
        );
        assert_eq!(
            search_conversations(&client, "Football"),
            vec![(
                group.to_string(),
                "Beach Crew".into(),
                "Football Club".into()
            )]
        );

        client.set_conversation_nickname(group, None).unwrap();
        assert!(search_conversations(&client, "Beach").is_empty());
        assert_eq!(
            search_conversations(&client, "Football"),
            vec![(group.to_string(), "Football Club".into(), String::new())]
        );
    }

    #[test]
    fn nicknamed_carrier_mms_group_is_found_without_addresses_or_group_metadata() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let group = ConversationId::new();
        {
            let store = client.lock().unwrap();
            add_message(&store.conn, group, 1_000);
        }
        client
            .set_conversation_nickname(group, Some("Study Group".into()))
            .unwrap();
        assert_eq!(
            search_conversations(&client, "Study"),
            vec![(group.to_string(), "Study Group".into(), String::new())]
        );

        client.set_conversation_nickname(group, None).unwrap();
        assert!(search_conversations(&client, "Study").is_empty());
    }

    #[test]
    fn nickname_or_group_metadata_without_visible_messages_does_not_appear_in_search() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let hidden = ConversationId::new();
        let cancelled = ConversationId::new();
        let cancelled_message;
        {
            let store = client.lock().unwrap();
            // (a) Names alone, with no message row, are not a visible conversation.
            set_nickname_row(&store.conn, &hidden.to_string(), Some("Hidden Crew"), 1);
            add_group_name(&store.conn, &hidden.to_string(), "Hidden Club");
            // (b) Its only message has been cancelled and confirmed.
            set_nickname_row(
                &store.conn,
                &cancelled.to_string(),
                Some("Cancelled Crew"),
                1,
            );
            cancelled_message = add_message(&store.conn, cancelled, 1_000);
            store.conn.execute(
                "INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES(?,?,?,'confirmed')",
                params![
                    cancelled_message,
                    uuid::Uuid::new_v4().to_string(),
                    DeviceId::new().to_string()
                ],
            )
            .unwrap();
        }
        assert!(search_conversations(&client, "Hidden").is_empty());
        assert!(search_conversations(&client, "Cancelled").is_empty());

        // (c) Once a visible message arrives, the names find the conversation.
        {
            let store = client.lock().unwrap();
            add_message(&store.conn, hidden, 2_000);
        }
        assert_eq!(
            search_conversations(&client, "Hidden"),
            vec![(
                hidden.to_string(),
                "Hidden Crew".into(),
                "Hidden Club".into()
            )]
        );
        assert_eq!(
            search_conversations(&client, "Club"),
            vec![(
                hidden.to_string(),
                "Hidden Crew".into(),
                "Hidden Club".into()
            )]
        );
        assert!(search_conversations(&client, "Cancelled").is_empty());
    }

    #[test]
    fn addressed_nickname_without_visible_messages_does_not_appear_in_search() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let direct = ConversationId::new();
        let cancelled_message;
        {
            let store = client.lock().unwrap();
            add_address(&store.conn, &direct.to_string(), "+15550001111");
            set_nickname_row(&store.conn, &direct.to_string(), Some("Quiet Lane"), 1);
            cancelled_message = add_message(&store.conn, direct, 1_000);
            store.conn.execute(
                "INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES(?,?,?,'confirmed')",
                params![
                    cancelled_message,
                    uuid::Uuid::new_v4().to_string(),
                    DeviceId::new().to_string()
                ],
            )
            .unwrap();
        }
        assert!(search_conversations(&client, "Quiet").is_empty());

        {
            let store = client.lock().unwrap();
            add_message(&store.conn, direct, 2_000);
        }
        assert_eq!(
            search_conversations(&client, "Quiet"),
            vec![(
                direct.to_string(),
                "Quiet Lane".into(),
                "+15550001111".into()
            )]
        );
    }

    #[test]
    fn renaming_conversation_between_pages_invalidates_search_cursor() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = nickname_test_client(&directory);
        let first = ConversationId::new();
        let second = ConversationId::new();
        {
            let store = client.lock().unwrap();
            add_message(&store.conn, first, 1_000);
            add_message(&store.conn, second, 2_000);
        }
        client
            .set_conversation_nickname(first, Some("Alpha One".into()))
            .unwrap();
        client
            .set_conversation_nickname(second, Some("Alpha Two".into()))
            .unwrap();
        let page = |cursor: Option<String>| {
            client.search_local(LocalSearchRequest {
                query: "Alpha".into(),
                kind: Some(SearchKind::Conversation),
                cursor,
                limit: Some(1),
            })
        };
        let cursor = page(None).unwrap().next_cursor.unwrap();
        client
            .set_conversation_nickname(second, Some("Alpha Renamed".into()))
            .unwrap();
        assert!(matches!(
            page(Some(cursor)),
            Err(Error::InvalidRequest("search cursor"))
        ));

        let group = ConversationId::new();
        {
            let store = client.lock().unwrap();
            add_message(&store.conn, group, 3_000);
        }
        apply_group_metadata(&client, group, "Alpha Club", 1);
        let cursor = page(None).unwrap().next_cursor.unwrap();
        apply_group_metadata(&client, group, "Beta Club", 2);
        assert!(matches!(
            page(Some(cursor)),
            Err(Error::InvalidRequest("search cursor"))
        ));
    }
}
