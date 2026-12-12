//! Personal conversation nicknames. A nickname is a last-writer-wins event that only this user
//! sees. Clearing it writes a tombstone, which also hides a nickname an older merged-away member
//! conversation still holds.

use super::*;

const CLOCK: &str = "conversation_nickname_clock";
pub(crate) const CONVERSATION_NAME_MAX_CHARS: usize = 100;
pub(crate) const CONVERSATION_NAME_MAX_BYTES: usize = 256;

/// Normalizes a user-entered conversation name. Tab, line feed, and carriage return become spaces;
/// other control, bidirectional, and zero-width characters are stripped; whitespace runs collapse.
/// `Ok(None)` means the input is empty after normalization and clears the name.
pub(crate) fn normalize_name_input(raw: &str) -> Result<Option<String>, Error> {
    let visible: String = raw
        .chars()
        .filter_map(|c| match c {
            '\t' | '\n' | '\r' => Some(' '),
            c if c.is_control() || is_hidden_format_char(c) => None,
            c => Some(c),
        })
        .collect();
    let normalized = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.chars().count() > CONVERSATION_NAME_MAX_CHARS
        || normalized.len() > CONVERSATION_NAME_MAX_BYTES
    {
        return Err(Error::InvalidRequest("conversation name"));
    }
    Ok(Some(normalized))
}

/// Bidirectional controls and zero-width characters, which are stripped from names.
fn is_hidden_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// Whether a stored name is already in normalized form. Any raw control character is rejected on the wire.
pub(crate) fn valid_stored_name(value: &str) -> bool {
    !value.chars().any(char::is_control)
        && matches!(normalize_name_input(value), Ok(Some(ref normalized)) if normalized == value)
}

pub(crate) fn valid_event(
    conversation_id: ConversationId,
    nickname: Option<&str>,
    logical_revision: u64,
    writer: &str,
    producer: &str,
) -> bool {
    !conversation_id.0.is_nil()
        && uuid::Uuid::parse_str(writer).is_ok()
        && writer == producer
        && logical_revision != 0
        && logical_revision < i64::MAX as u64
        && nickname.is_none_or(valid_stored_name)
}

pub(crate) fn apply(
    conn: &Connection,
    conversation_id: ConversationId,
    nickname: Option<&str>,
    revision: u64,
    writer: &str,
    producer: &str,
    sequence: u64,
) -> Result<(), Error> {
    let revision = i64::try_from(revision)
        .map_err(|_| Error::InvalidRequest("conversation nickname revision"))?;
    let sequence = i64::try_from(sequence)
        .map_err(|_| Error::InvalidRequest("conversation nickname sequence"))?;
    let clock = get_meta(conn, CLOCK)?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    set_meta(conn, CLOCK, &clock.max(revision).to_string())?;
    conn.execute("INSERT INTO conversation_nicknames(conversation_id,nickname,logical_revision,writer_device_id,producer_device_id,source_sequence) VALUES(?,?,?,?,?,?) ON CONFLICT(conversation_id) DO UPDATE SET nickname=excluded.nickname,logical_revision=excluded.logical_revision,writer_device_id=excluded.writer_device_id,producer_device_id=excluded.producer_device_id,source_sequence=excluded.source_sequence WHERE excluded.logical_revision>conversation_nicknames.logical_revision OR (excluded.logical_revision=conversation_nicknames.logical_revision AND (excluded.writer_device_id>conversation_nicknames.writer_device_id OR (excluded.writer_device_id=conversation_nicknames.writer_device_id AND excluded.source_sequence>conversation_nicknames.source_sequence)))", params![conversation_id.to_string(), nickname, revision, writer, producer, sequence])?;
    Ok(())
}

/// The winning nickname of the canonical conversation `id`, as a scalar subquery. It is NULL when
/// no row exists or when the winning row is a clear, so an older merged member never resurfaces.
pub(crate) fn winner_sql(id: &str) -> String {
    format!(
        "(SELECT n.nickname FROM conversation_nicknames n WHERE n.conversation_id IN ({}) ORDER BY n.logical_revision DESC,n.writer_device_id DESC,n.source_sequence DESC,n.conversation_id DESC LIMIT 1)",
        conversation_pinning::canonical_members_sql(id)
    )
}

/// The batched nickname read for `count` ids, bound as `?1..?count`. Each output row is `(id, nickname)`.
fn nicknames_sql(count: usize) -> String {
    let values = (1..=count)
        .map(|index| format!("(?{index})"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "WITH ids(id) AS (VALUES {values}) SELECT ids.id,{} FROM ids",
        winner_sql("ids.id")
    )
}

fn nickname_in(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<Option<String>, Error> {
    let sql = format!("SELECT {}", winner_sql("?1"));
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([conversation_id.to_string()], |row| row.get(0))?)
}

/// Writes one nickname event inside the caller's transaction. Keys are checked by the caller.
fn set_nickname_in(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    conversation_id: ConversationId,
    nickname: Option<String>,
) -> Result<(), Error> {
    let nickname = match nickname {
        Some(raw) => normalize_name_input(&raw)?,
        None => None,
    };
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id=?1) OR EXISTS(SELECT 1 FROM network_conversations WHERE conversation_id=?1)",
        [conversation_id.to_string()],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(Error::InvalidRequest("conversation nickname"));
    }
    let existing: Option<i64> = tx.query_row(
        &format!(
            "SELECT MAX(logical_revision) FROM conversation_nicknames WHERE conversation_id IN ({})",
            conversation_pinning::canonical_members_sql("?1")
        ),
        [conversation_id.to_string()],
        |row| row.get(0),
    )?;
    let revision = reserve_lww_revision(tx, CLOCK, existing, "conversation nickname revision")?;
    let writer = ctx.device_id.to_string();
    let (_, sequence) = enqueue(
        tx,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::ConversationNickname {
            conversation_id,
            nickname: nickname.clone(),
            logical_revision: revision,
            writer_device_id: writer.clone(),
        },
    )?;
    apply(
        tx,
        conversation_id,
        nickname.as_deref(),
        revision,
        &writer,
        &writer,
        sequence,
    )?;
    Ok(())
}

impl Client {
    /// Sets (or, with `None` or an empty name, clears) this user's nickname for a conversation.
    pub fn set_conversation_nickname(
        &self,
        conversation_id: ConversationId,
        nickname: Option<String>,
    ) -> Result<(), Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        conversation_folders::ensure_keys(&ctx)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_nickname_in(&tx, &ctx, conversation_id, nickname)?;
        Ok(tx.commit()?)
    }

    /// The personal nickname of a conversation, or `None` when it has none.
    pub fn conversation_nickname(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<String>, Error> {
        let guard = self.lock()?;
        nickname_in(&guard.conn, conversation_id)
    }

    /// `conversation_nickname` for many ids in one query, in input order. Unknown ids read as `None`.
    pub fn conversation_nicknames(
        &self,
        conversation_ids: &[ConversationId],
    ) -> Result<Vec<(ConversationId, Option<String>)>, Error> {
        if conversation_ids.len() > super::networks::store::MAX_CONVERSATION_BATCH {
            return Err(Error::InvalidRequest("conversation batch"));
        }
        if conversation_ids.is_empty() {
            return Ok(Vec::new());
        }
        let guard = self.lock()?;
        let ids: Vec<String> = conversation_ids.iter().map(ToString::to_string).collect();
        let sql = nicknames_sql(ids.len());
        let mut statement = guard.conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut nicknames = std::collections::HashMap::new();
        for row in rows {
            let (id, nickname) = row?;
            let id: ConversationId = id.parse().map_err(|_| Error::Database)?;
            nicknames.insert(id, nickname);
        }
        Ok(conversation_ids
            .iter()
            .map(|id| (*id, nicknames.get(id).cloned().flatten()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_crypto::{create_vault_check_header, derive_root_key};

    const WRITER_LOW: &str = "00000000-0000-4000-8000-000000000001";
    const WRITER_HIGH: &str = "00000000-0000-4000-8000-000000000002";

    fn open_client(dir: &tempfile::TempDir, name: &str, key: u8) -> Client {
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join(name),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[key; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        client
    }

    fn capture(client: &Client, provider_id: &str) -> ConversationId {
        client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "hello".into(),
                provider_message_id: Some(provider_id.into()),
                imported: false,
            })
            .unwrap()
            .conversation_id
    }

    #[test]
    fn normalization_strips_hidden_characters_and_collapses_whitespace() {
        assert_eq!(
            normalize_name_input("  Mom\u{200b}  \u{202e}Family  ").unwrap(),
            Some("Mom Family".to_owned())
        );
        assert_eq!(
            normalize_name_input("a    b").unwrap(),
            Some("a b".to_owned())
        );
    }

    #[test]
    fn normalization_maps_whitespace_controls_and_strips_other_controls() {
        assert_eq!(
            normalize_name_input("Team\nAlpha").unwrap(),
            Some("Team Alpha".to_owned())
        );
        assert_eq!(
            normalize_name_input("a\tb\rc").unwrap(),
            Some("a b c".to_owned())
        );
        assert_eq!(
            normalize_name_input("A\u{0000}B").unwrap(),
            Some("AB".to_owned())
        );
        assert_eq!(normalize_name_input("\u{0007}\u{0000}").unwrap(), None);
    }

    #[test]
    fn stored_names_reject_raw_control_characters() {
        assert!(!valid_stored_name("A\u{0000}B"));
        assert!(!valid_stored_name("A\nB"));
    }

    #[test]
    fn empty_and_invisible_only_input_clears_the_name() {
        assert_eq!(normalize_name_input("").unwrap(), None);
        assert_eq!(normalize_name_input("\u{200b} \u{feff}").unwrap(), None);
    }

    #[test]
    fn length_limits_count_characters_and_utf8_bytes() {
        assert!(normalize_name_input(&"é".repeat(100)).is_ok());
        assert!(normalize_name_input(&"é".repeat(101)).is_err());
        assert!(normalize_name_input(&"漢".repeat(85)).is_ok());
        assert!(normalize_name_input(&"漢".repeat(86)).is_err());
        assert!(normalize_name_input(&"漢".repeat(100)).is_err());
    }

    #[test]
    fn stored_names_must_already_be_normalized() {
        assert!(valid_stored_name("Mom Family"));
        assert!(!valid_stored_name(" Mom"));
        assert!(!valid_stored_name(""));
        assert!(!valid_stored_name("Mom\u{200b}"));
    }

    #[test]
    fn lww_tie_break_picks_higher_writer_then_ignores_stale_writers() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = open_client(&dir, "lww.db", 11);
        let id = ConversationId::new();
        {
            let store = client.lock().unwrap();
            apply(&store.conn, id, Some("loser"), 1, WRITER_LOW, WRITER_LOW, 9).unwrap();
            apply(
                &store.conn,
                id,
                Some("winner"),
                1,
                WRITER_HIGH,
                WRITER_HIGH,
                1,
            )
            .unwrap();
            apply(&store.conn, id, Some("stale"), 1, WRITER_LOW, WRITER_LOW, 2).unwrap();
        }
        assert_eq!(
            client.conversation_nickname(id).unwrap().as_deref(),
            Some("winner")
        );
    }

    #[test]
    fn clear_tombstone_hides_older_merged_member_nickname() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = open_client(&dir, "tombstone.db", 12);
        let source = ConversationId::new();
        let cleared_target = ConversationId::new();
        let plain_target = ConversationId::new();
        let other_source = ConversationId::new();
        {
            let store = client.lock().unwrap();
            apply(
                &store.conn,
                source,
                Some("Old name"),
                1,
                WRITER_LOW,
                WRITER_LOW,
                1,
            )
            .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
                    params![source.to_string(), cleared_target.to_string()],
                )
                .unwrap();
            apply(
                &store.conn,
                cleared_target,
                None,
                2,
                WRITER_HIGH,
                WRITER_HIGH,
                2,
            )
            .unwrap();

            apply(
                &store.conn,
                other_source,
                Some("Kept name"),
                1,
                WRITER_LOW,
                WRITER_LOW,
                3,
            )
            .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
                    params![other_source.to_string(), plain_target.to_string()],
                )
                .unwrap();
        }
        assert_eq!(client.conversation_nickname(cleared_target).unwrap(), None);
        assert_eq!(
            client
                .conversation_nickname(plain_target)
                .unwrap()
                .as_deref(),
            Some("Kept name"),
            "without a tombstone the merged member's nickname still applies"
        );
    }

    #[test]
    fn set_read_and_clear_flow_through_the_conversation_list() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = open_client(&dir, "roundtrip.db", 13);
        let conversation = capture(&client, "nick-roundtrip");
        client
            .set_conversation_nickname(conversation, Some("  Mom   ".into()))
            .unwrap();
        assert_eq!(
            client
                .conversation_nickname(conversation)
                .unwrap()
                .as_deref(),
            Some("Mom")
        );
        let listed = client.list_conversations().unwrap();
        assert_eq!(
            listed
                .iter()
                .find(|row| row.conversation_id == conversation)
                .unwrap()
                .nickname
                .as_deref(),
            Some("Mom")
        );
        let projected = client.list_conversation_projections().unwrap();
        assert_eq!(
            projected
                .iter()
                .find(|row| row.summary.conversation_id == conversation)
                .unwrap()
                .summary
                .nickname
                .as_deref(),
            Some("Mom")
        );
        client
            .set_conversation_nickname(conversation, Some("   ".into()))
            .unwrap();
        assert_eq!(client.conversation_nickname(conversation).unwrap(), None);
    }

    #[test]
    fn set_rejects_invalid_names_and_unknown_conversations() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = open_client(&dir, "reject.db", 14);
        let conversation = capture(&client, "nick-reject");
        assert!(matches!(
            client.set_conversation_nickname(conversation, Some("x".repeat(101))),
            Err(Error::InvalidRequest("conversation name"))
        ));
        assert!(matches!(
            client.set_conversation_nickname(ConversationId::new(), Some("x".into())),
            Err(Error::InvalidRequest("conversation nickname"))
        ));
    }

    #[test]
    fn batched_reads_keep_input_order_and_bound_the_batch() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = open_client(&dir, "batch.db", 15);
        let named = capture(&client, "nick-batch");
        let unknown = ConversationId::new();
        client
            .set_conversation_nickname(named, Some("Alpha".into()))
            .unwrap();
        assert_eq!(
            client.conversation_nicknames(&[unknown, named]).unwrap(),
            vec![(unknown, None), (named, Some("Alpha".to_owned()))]
        );
        assert!(client.conversation_nicknames(&[]).unwrap().is_empty());
        let too_many = vec![unknown; super::networks::store::MAX_CONVERSATION_BATCH + 1];
        assert!(matches!(
            client.conversation_nicknames(&too_many),
            Err(Error::InvalidRequest("conversation batch"))
        ));
    }

    #[test]
    fn malformed_authenticated_nickname_events_are_quarantined_as_invalid_payload() {
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let producer = DeviceId::new();
        let config = ClientConfig {
            database_path: dir.path().join("invalid-nickname.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config, DatabaseKey::new(&[16; 32]).unwrap()).unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();

        let seal_plain = |plain: Vec<u8>, sequence| {
            let mut envelope = Envelope {
                owner_only: false,
                protocol_version: PROTOCOL_VERSION,
                envelope_id: EnvelopeId::new(),
                command_id: None,
                vault_id,
                producer_device_id: producer,
                producer_sequence: SourceSequence(sequence),
                key_epoch: 1,
                crypto_suite: profile.crypto_suite,
                profile_fingerprint: profile.fingerprint().unwrap(),
                purpose: EnvelopePurpose::Event,
                route: None,
                compaction: None,
                origin_tag: None,
                ciphertext: Vec::new(),
            };
            envelope.ciphertext =
                seal_frame(&encrypt(&event_key, &envelope.aad_bytes().unwrap(), &plain).unwrap());
            envelope
        };
        let conversation = ConversationId::new();
        let invalid = [
            PrivatePayload::ConversationNickname {
                conversation_id: conversation,
                nickname: Some("Mom".into()),
                logical_revision: 1,
                writer_device_id: DeviceId::new().to_string(),
            },
            PrivatePayload::ConversationNickname {
                conversation_id: conversation,
                nickname: Some("Mom".into()),
                logical_revision: 0,
                writer_device_id: producer.to_string(),
            },
            PrivatePayload::ConversationNickname {
                conversation_id: conversation,
                nickname: Some("bad\u{7}".into()),
                logical_revision: 1,
                writer_device_id: producer.to_string(),
            },
            PrivatePayload::ConversationNickname {
                conversation_id: conversation,
                nickname: Some("  padded ".into()),
                logical_revision: 1,
                writer_device_id: producer.to_string(),
            },
        ];
        for (index, payload) in invalid.into_iter().enumerate() {
            let plain = serde_json::to_vec(&payload).unwrap();
            client
                .ingest(
                    &seal_plain(plain, index as u64 + 1),
                    Cursor(index as u64 + 1),
                )
                .unwrap();
        }
        let malformed_shape = serde_json::json!({
            "kind": "conversation_nickname",
            "conversation_id": "not-a-uuid",
            "nickname": "Mom",
            "logical_revision": 1,
            "writer_device_id": producer.to_string(),
        });
        client
            .ingest(
                &seal_plain(serde_json::to_vec(&malformed_shape).unwrap(), 5),
                Cursor(5),
            )
            .unwrap();
        let report = client.apply_pending(10).unwrap();
        assert_eq!((report.applied, report.quarantined), (0, 5));
        assert!(
            client
                .quarantined()
                .unwrap()
                .iter()
                .all(|record| record.reason == QuarantineReason::InvalidPayload)
        );
        assert_eq!(client.conversation_nickname(conversation).unwrap(), None);
    }

    #[test]
    fn nickname_compaction_identity_is_keyed_by_conversation() {
        let conversation = ConversationId::new();
        let payload = PrivatePayload::ConversationNickname {
            conversation_id: conversation,
            nickname: None,
            logical_revision: 1,
            writer_device_id: DeviceId::new().to_string(),
        };
        assert_eq!(
            crate::compaction::compaction_identity(&payload),
            Some(format!("conversation-nickname:{conversation}"))
        );
    }

    #[test]
    fn decoder_nineteen_recovery_projects_a_previously_unknown_nickname() {
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let producer = DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("recovery-nickname.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[17; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();

        let conversation = ConversationId::new();
        let payload = PrivatePayload::ConversationNickname {
            conversation_id: conversation,
            nickname: Some("Mom".into()),
            logical_revision: 1,
            writer_device_id: producer.to_string(),
        };
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: producer,
            producer_sequence: SourceSequence(1),
            key_epoch: 1,
            crypto_suite: profile.crypto_suite,
            profile_fingerprint: profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        envelope.ciphertext = seal_frame(
            &encrypt(
                &event_key,
                &envelope.aad_bytes().unwrap(),
                &serde_json::to_vec(&payload).unwrap(),
            )
            .unwrap(),
        );
        client.ingest(&envelope, Cursor(1)).unwrap();
        {
            let mut store = client.lock().unwrap();
            let (conn, ctx) = store.parts();
            conn.execute(
                "UPDATE journal SET status='applied',reason=? WHERE cursor=1",
                params![UNKNOWN_KIND_REASON],
            )
            .unwrap();
            crate::set_meta(conn, "decoder_revision:1", "18").unwrap();
            crate::recover_decoder_revision(conn, &ctx, 1, &mut |_| {}).unwrap();
        }
        assert_eq!(
            client
                .conversation_nickname(conversation)
                .unwrap()
                .as_deref(),
            Some("Mom")
        );
    }

    #[test]
    fn decoder_revision_nineteen_is_the_recovery_marker() {
        assert_eq!(DECODER_REVISION, "19");
        assert!(decoder_recovery_needs_applied(Some("18")));
        assert!(!decoder_recovery_needs_applied(Some("19")));
    }
}
