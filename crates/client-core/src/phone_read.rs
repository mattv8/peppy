use super::*;

pub const PHONE_READ_EFFECT_TTL_MS: i64 = 86_400_000;
const PHONE_READ_BATCH_MAX: usize = 100;

#[cfg(test)]
pub(crate) mod idle_lock_test {
    use crate::*;
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use std::time::Duration;

    pub(crate) struct Fixture {
        pub(crate) client: Client,
        pub(crate) writer: Connection,
        pub(crate) observer: Connection,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("idle.db");
            let vault_id = VaultId::new();
            let profile = KeyProfile::new(vault_id.0, 1).unwrap();
            let passphrase = "correct horse battery staple";
            let root = derive_root_key(passphrase, &profile).unwrap();
            let header = create_vault_check_header(&root, profile.clone()).unwrap();
            let client = Client::open(
                ClientConfig {
                    database_path: path.clone(),
                    vault_id,
                    device_id: DeviceId::new(),
                },
                DatabaseKey::new(&[9; 32]).unwrap(),
            )
            .unwrap();
            client.unlock(&profile, &header, passphrase).unwrap();
            {
                let store = client.lock().unwrap();
                store.conn.busy_timeout(Duration::ZERO).unwrap();
                let mode: String = store
                    .conn
                    .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(mode.to_lowercase(), "wal");
            }
            let connect = || {
                let conn = Connection::open(&path).unwrap();
                conn.execute_batch("PRAGMA key = \"x'0909090909090909090909090909090909090909090909090909090909090909'\"; PRAGMA cipher_compatibility=4;").unwrap();
                conn.busy_timeout(Duration::ZERO).unwrap();
                conn
            };
            Self {
                client,
                writer: connect(),
                observer: connect(),
                _dir: dir,
            }
        }

        pub(crate) fn idle(&self, operation: impl FnOnce()) {
            let version = self.version();
            self.writer.execute_batch("BEGIN IMMEDIATE").unwrap();
            operation();
            self.writer.execute_batch("ROLLBACK").unwrap();
            assert_eq!(self.version(), version);
        }

        pub(crate) fn version(&self) -> i64 {
            self.observer
                .query_row("PRAGMA data_version", [], |r| r.get(0))
                .unwrap()
        }
    }
}

#[cfg(test)]
mod idle_tests {
    use super::idle_lock_test::Fixture;
    use super::*;

    #[test]
    fn phone_read_idle_and_expiration_under_writer_contention() {
        let fixture = Fixture::new();
        let id = MessageId::new();
        let row = ProviderRowRef {
            source_generation: "generation".into(),
            subscription_id: "sim".into(),
            provider_message_id: "provider".into(),
            provider_thread_id: "thread".into(),
            provider_date_ms: 1,
            source_row_fingerprint: "fingerprint".into(),
        };
        fixture.idle(|| {
            assert!(
                fixture
                    .client
                    .pending_phone_read_effects(100, 10)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                fixture
                    .client
                    .consume_phone_read_effects(&[id], std::slice::from_ref(&row), 100)
                    .unwrap(),
                0
            );
        });
        {
            let store = fixture.client.lock().unwrap();
            store.conn.execute("UPDATE gateway_settings SET phone_read_enabled=1,sms_sync_enabled=1 WHERE id=1", []).unwrap();
            store.conn.execute("INSERT INTO phone_read_effects(message_id,source_generation,subscription_id,provider_message_id,provider_thread_id,provider_date_ms,source_row_fingerprint,created_at_ms) VALUES(?,?,?,?,?,?,?,?)",
                params![id.to_string(), row.source_generation, row.subscription_id, row.provider_message_id, row.provider_thread_id, row.provider_date_ms, row.source_row_fingerprint, 100_i64]).unwrap();
        }
        fixture.idle(|| {
            assert_eq!(
                fixture
                    .client
                    .pending_phone_read_effects(100, 10)
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                fixture
                    .client
                    .consume_phone_read_effects(&[id], std::slice::from_ref(&row), 100)
                    .unwrap(),
                0
            );
        });
        {
            let store = fixture.client.lock().unwrap();
            store
                .conn
                .execute(
                    "UPDATE gateway_settings SET phone_read_enabled=0 WHERE id=1",
                    [],
                )
                .unwrap();
        }
        fixture.idle(|| {
            assert!(
                fixture
                    .client
                    .pending_phone_read_effects(100, 10)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                fixture
                    .client
                    .consume_phone_read_effects(&[id], std::slice::from_ref(&row), 100)
                    .unwrap(),
                0
            );
        });
        let before = fixture.version();
        assert_eq!(
            fixture
                .client
                .consume_phone_read_effects(&[id], &[row], 101 + PHONE_READ_EFFECT_TTL_MS)
                .unwrap(),
            0
        );
        assert_ne!(fixture.version(), before);
        let store = fixture.client.lock().unwrap();
        let retired: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM phone_read_effect_terminals WHERE message_id=?)",
                [id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(retired);
    }

    #[test]
    fn current_seen_effect_is_consumed() {
        let fixture = Fixture::new();
        let mut settings = fixture.client.gateway_settings().unwrap();
        settings.phone_read_enabled = true;
        fixture.client.set_gateway_settings(settings).unwrap();
        let input = SmsAcquisitionInput {
            source: SmsSource {
                source_generation: "generation".into(),
                subscription_id: "sim".into(),
                provider_message_id: "provider".into(),
                provider_thread_id: Some("thread".into()),
                broadcast_id: None,
            },
            direction: Direction::Incoming,
            sender_address: Some("+15555550123".into()),
            recipients: vec![],
            body: "hello".into(),
            imported: false,
            sent_at_ms: Some(100),
            date_sent_ms: Some(100),
            creator: None,
            provider_read: None,
            source_row_fingerprint: "fingerprint".into(),
        };
        let acquisition = fixture.client.begin_sms_acquisition(input).unwrap();
        let captured = fixture
            .client
            .complete_sms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        assert!(fixture.client.mark_seen(captured.message_id).unwrap());
        let effects = fixture.client.pending_phone_read_effects(100, 10).unwrap();
        assert_eq!(effects.len(), 1);
        let before = fixture.version();
        assert_eq!(
            fixture
                .client
                .consume_phone_read_effects(&[captured.message_id], &[effects[0].row.clone()], 100)
                .unwrap(),
            1
        );
        assert_ne!(fixture.version(), before);
        assert!(
            fixture
                .client
                .pending_phone_read_effects(100, 10)
                .unwrap()
                .is_empty()
        );
    }
}
const PHONE_READ_ENABLED_SQL: &str =
    "SELECT phone_read_enabled AND sms_sync_enabled FROM gateway_settings WHERE id=1";
const PHONE_READ_INGEST_ENABLED_SQL: &str = "SELECT phone_read_enabled AND sms_sync_enabled AND (?='sms' OR mms_sync_enabled) FROM gateway_settings WHERE id=1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRowRef {
    pub source_generation: String,
    pub subscription_id: String,
    pub provider_message_id: String,
    pub provider_thread_id: String,
    pub provider_date_ms: i64,
    pub source_row_fingerprint: String,
}

/// The Android provider namespace that supplied a phone-read observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneReadTransport {
    Sms,
    Mms,
}

/// A locally acquired incoming message that Android may reconcile with a provider `read=1` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneReadCandidate {
    pub message_id: MessageId,
    pub transport: PhoneReadTransport,
    pub local_order: i64,
    pub row: ProviderRowRef,
    pub transaction_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneReadEffect {
    pub message_id: MessageId,
    pub row: ProviderRowRef,
}

impl Client {
    /// Lists bounded, exact incoming acquisition evidence for Android's read-only provider scan.
    pub fn phone_read_candidates(
        &self,
        transport: PhoneReadTransport,
        source_generation: &str,
        after_order: i64,
        limit: u32,
    ) -> Result<Vec<PhoneReadCandidate>, Error> {
        if after_order < 0 {
            return Err(Error::InvalidRequest(
                "phone-read cursor must not be negative",
            ));
        }
        let store = self.lock()?;
        if restore_guarded(&store.conn)?
            || store
                .active_epoch
                .is_none_or(|epoch| !store.keys.contains_key(&epoch))
        {
            return Ok(Vec::new());
        }
        if !phone_read_ingest_enabled(&store.conn, transport)? {
            return Ok(Vec::new());
        }
        let limit = i64::from(limit.min(PHONE_READ_BATCH_MAX as u32));
        let query = match transport {
            PhoneReadTransport::Sms => {
                "SELECT a.message_id,a.local_order,a.source_generation,a.subscription_id,a.provider_message_id,COALESCE(json_extract(a.input,'$.source.provider_thread_id'),''),json_extract(a.input,'$.sent_at_ms'),a.source_row_fingerprint FROM sms_acquisitions a JOIN messages m ON m.id=a.message_id WHERE a.source_generation=? AND a.local_order>? AND m.seen=0 AND a.direction='incoming' AND a.state='complete' AND json_extract(a.input,'$.imported')=0 AND json_extract(a.input,'$.sent_at_ms')>0 AND COALESCE(json_extract(a.input,'$.source.provider_thread_id'),'')!='' ORDER BY a.local_order LIMIT ?"
            }
            PhoneReadTransport::Mms => {
                "SELECT a.message_id,a.local_order,a.source_generation,a.subscription_id,a.provider_message_id,COALESCE(json_extract(a.input,'$.source.provider_thread_id'),''),json_extract(a.input,'$.observed_at_ms'),json_extract(a.input,'$.transaction_id') FROM mms_acquisitions a JOIN messages m ON m.id=a.message_id WHERE a.source_generation=? AND a.local_order>? AND m.seen=0 AND a.direction='incoming' AND a.state='complete' AND json_extract(a.input,'$.imported')=0 AND json_extract(a.input,'$.observed_at_ms')>0 AND COALESCE(json_extract(a.input,'$.source.provider_thread_id'),'')!='' ORDER BY a.local_order LIMIT ?"
            }
        };
        let mut statement = store.conn.prepare(query)?;
        statement
            .query_map(params![source_generation, after_order, limit], |row| {
                Ok(PhoneReadCandidate {
                    message_id: parse(&row.get::<_, String>(0)?)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    transport,
                    local_order: row.get(1)?,
                    row: ProviderRowRef {
                        source_generation: row.get(2)?,
                        subscription_id: row.get(3)?,
                        provider_message_id: row.get(4)?,
                        provider_thread_id: row.get(5)?,
                        provider_date_ms: row.get(6)?,
                        source_row_fingerprint: match transport {
                            PhoneReadTransport::Sms => row.get(7)?,
                            PhoneReadTransport::Mms => String::new(),
                        },
                    },
                    transaction_id: match transport {
                        PhoneReadTransport::Sms => None,
                        PhoneReadTransport::Mms => row.get(7)?,
                    },
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Accepts only current acquisition evidence, then queues encrypted per-message read state.
    /// This deliberately does not enqueue a local Peppy-to-phone effect.
    pub fn apply_phone_reads(&self, candidates: &[PhoneReadCandidate]) -> Result<u32, Error> {
        if candidates.len() > PHONE_READ_BATCH_MAX {
            return Err(Error::InvalidRequest(
                "phone-read batch exceeds the maximum size",
            ));
        }
        if candidates.is_empty() {
            return Ok(0);
        }
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut applied = 0_u32;
        for candidate in candidates {
            if phone_read_candidate_current(&tx, candidate)?
                && capture_read_ingest_eligible(&tx, &ctx, candidate.transport)?
            {
                record_seen(&tx, candidate.message_id)?;
                enqueue_without_sealing(
                    &tx,
                    &ctx,
                    EnvelopePurpose::Event,
                    None,
                    None,
                    &PrivatePayload::ReadState {
                        message_id: candidate.message_id,
                    },
                )?;
                applied += 1;
            }
        }
        if applied > 0 {
            seal_pending(&tx, &ctx, MAX_SEAL_BATCH)?;
        }
        tx.commit()?;
        Ok(applied)
    }

    pub fn pending_phone_read_effects(
        &self,
        now_ms: i64,
        limit: u32,
    ) -> Result<Vec<PhoneReadEffect>, Error> {
        let mut store = self.lock()?;
        if restore_guarded(&store.conn)?
            || store
                .active_epoch
                .is_none_or(|epoch| !store.keys.contains_key(&epoch))
        {
            return Ok(Vec::new());
        }
        if !has_expired_effects(&store.conn, now_ms)? {
            return pending_effects(&store.conn, limit);
        }
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        retire_expired(&tx, now_ms)?;
        let effects = pending_effects(&tx, limit)?;
        tx.commit()?;
        Ok(effects)
    }

    pub fn complete_phone_read_effects(&self, message_ids: &[MessageId]) -> Result<(), Error> {
        let mut store = self.lock()?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        retire_effects(&tx, message_ids)?;
        tx.commit()?;
        Ok(())
    }

    pub fn sms_provider_rows_seen(&self, rows: &[ProviderRowRef]) -> Result<bool, Error> {
        if rows.is_empty() {
            return Ok(false);
        }
        let store = self.lock()?;
        rows_seen_tx(&store.conn, rows)
    }

    pub fn consume_phone_read_effects(
        &self,
        message_ids: &[MessageId],
        rows: &[ProviderRowRef],
        now_ms: i64,
    ) -> Result<u32, Error> {
        if message_ids.is_empty() || rows.is_empty() || !unique_ids(message_ids) {
            return Ok(0);
        }
        let mut store = self.lock()?;
        if restore_guarded(&store.conn)?
            || store
                .active_epoch
                .is_none_or(|epoch| !store.keys.contains_key(&epoch))
        {
            return Ok(0);
        }
        if !has_expired_effects(&store.conn, now_ms)?
            && !effects_consumable(&store.conn, message_ids, rows)?
        {
            return Ok(0);
        }
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        retire_expired(&tx, now_ms)?;
        if !effects_consumable(&tx, message_ids, rows)? {
            tx.commit()?;
            return Ok(0);
        }
        retire_effects(&tx, message_ids)?;
        tx.commit()?;
        u32::try_from(message_ids.len()).map_err(|_| Error::Database)
    }
}

fn pending_effects(conn: &Connection, limit: u32) -> Result<Vec<PhoneReadEffect>, Error> {
    if !phone_read_enabled(conn)? {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare(
            "SELECT message_id,source_generation,subscription_id,provider_message_id,provider_thread_id,provider_date_ms,source_row_fingerprint FROM phone_read_effects ORDER BY created_at_ms LIMIT ?",
        )?;
    let effects = statement
        .query_map(params![i64::from(limit)], |row| {
            Ok(PhoneReadEffect {
                message_id: parse(&row.get::<_, String>(0)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                row: ProviderRowRef {
                    source_generation: row.get(1)?,
                    subscription_id: row.get(2)?,
                    provider_message_id: row.get(3)?,
                    provider_thread_id: row.get(4)?,
                    provider_date_ms: row.get(5)?,
                    source_row_fingerprint: row.get(6)?,
                },
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(effects)
}

fn effects_consumable(
    conn: &Connection,
    message_ids: &[MessageId],
    rows: &[ProviderRowRef],
) -> Result<bool, Error> {
    if !phone_read_enabled(conn)? {
        return Ok(false);
    }
    let Some(requested) = requested_effect_rows(conn, message_ids)? else {
        return Ok(false);
    };
    let scope = EffectScope::from(&requested[0]);
    let mut requested_are_current = true;
    for row in &requested {
        requested_are_current &= row_seen(conn, row)?;
    }
    if requested.iter().any(|row| EffectScope::from(row) != scope)
        || !requested_are_current
        || rows.iter().any(|row| EffectScope::from(row) != scope)
        || !rows_seen_tx(conn, rows)?
    {
        return Ok(false);
    }
    Ok(true)
}

pub(crate) fn enqueue_phone_read_effect_tx(
    tx: &rusqlite::Transaction<'_>,
    message_id: MessageId,
    now_ms: i64,
    ctx: &crate::Ctx<'_>,
    origin: crate::rcs_read::ReadOrigin,
) -> Result<(), Error> {
    if restore_guarded(tx)? || !phone_read_enabled(tx)? {
        return Ok(());
    }
    insert_phone_read_effect(tx, message_id, now_ms)?;
    if origin == crate::rcs_read::ReadOrigin::User
        && capture_read_ingest_eligible(tx, ctx, PhoneReadTransport::Sms)?
    {
        crate::rcs_read::enqueue_effect(tx, message_id, now_ms)?;
    }
    Ok(())
}

pub(crate) fn enqueue_phone_read_effect(
    conn: &Connection,
    message_id: MessageId,
    now_ms: i64,
    ctx: &crate::Ctx<'_>,
    origin: crate::rcs_read::ReadOrigin,
) -> Result<(), Error> {
    if restore_guarded(conn)? {
        return Ok(());
    }
    let enabled: bool = conn.query_row(PHONE_READ_ENABLED_SQL, [], |row| row.get(0))?;
    if !enabled {
        return Ok(());
    }
    insert_phone_read_effect(conn, message_id, now_ms)?;
    if origin == crate::rcs_read::ReadOrigin::User
        && capture_read_ingest_eligible(conn, ctx, PhoneReadTransport::Sms)?
    {
        crate::rcs_read::enqueue_effect(conn, message_id, now_ms)?;
    }
    Ok(())
}

pub(crate) fn retire_all_phone_read_effects(tx: &rusqlite::Transaction<'_>) -> Result<(), Error> {
    tx.execute(
        "INSERT OR IGNORE INTO phone_read_effect_terminals(message_id) SELECT message_id FROM phone_read_effects",
        [],
    )?;
    tx.execute("DELETE FROM phone_read_effects", [])?;
    crate::rcs_read::clear_read_state(tx)?;
    Ok(())
}

fn phone_read_enabled(conn: &Connection) -> Result<bool, Error> {
    conn.query_row(PHONE_READ_ENABLED_SQL, [], |row| row.get(0))
        .map_err(Into::into)
}

pub(crate) fn phone_read_ingest_enabled(
    conn: &Connection,
    transport: PhoneReadTransport,
) -> Result<bool, Error> {
    conn.query_row(
        PHONE_READ_INGEST_ENABLED_SQL,
        [match transport {
            PhoneReadTransport::Sms => "sms",
            PhoneReadTransport::Mms => "mms",
        }],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub(crate) fn capture_read_ingest_eligible(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    transport: PhoneReadTransport,
) -> Result<bool, Error> {
    Ok(ctx
        .active_epoch
        .is_some_and(|epoch| ctx.keys.contains_key(&epoch))
        && !restore_guarded(conn)?
        && phone_read_ingest_enabled(conn, transport)?)
}

pub(crate) struct CapturedRead {
    pub transport: PhoneReadTransport,
    pub provider_read: Option<bool>,
    pub incoming: bool,
    pub imported: bool,
    pub message_id: MessageId,
    pub message_exists: bool,
}

/// Records provider `read=1` capture evidence without making a Peppy-to-phone effect.
///
/// When `message_exists` is true the message envelope has already been published, so this
/// `ReadState` necessarily receives a higher outbox sequence than that envelope.
pub(crate) fn observe_captured_read(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    read: CapturedRead,
) -> Result<bool, Error> {
    if read.provider_read != Some(true)
        || !read.incoming
        || read.imported
        || !capture_read_ingest_eligible(conn, ctx, read.transport)?
    {
        return Ok(false);
    }
    if read.message_exists
        && conn.query_row(
            "SELECT seen FROM messages WHERE id=?",
            [read.message_id.to_string()],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(false);
    }
    record_seen(conn, read.message_id)?;
    enqueue_without_sealing(
        conn,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::ReadState {
            message_id: read.message_id,
        },
    )?;
    Ok(true)
}

fn phone_read_candidate_current(
    tx: &rusqlite::Transaction<'_>,
    candidate: &PhoneReadCandidate,
) -> Result<bool, Error> {
    let row = &candidate.row;
    if candidate.local_order <= 0
        || row.provider_date_ms <= 0
        || row.provider_thread_id.is_empty()
        || (candidate.transport == PhoneReadTransport::Sms
            && (row.source_row_fingerprint.is_empty() || candidate.transaction_id.is_some()))
        || (candidate.transport == PhoneReadTransport::Mms
            && !row.source_row_fingerprint.is_empty())
    {
        return Ok(false);
    }
    let sql = match candidate.transport {
        PhoneReadTransport::Sms => {
            "SELECT EXISTS(SELECT 1 FROM sms_acquisitions a JOIN messages m ON m.id=a.message_id WHERE a.message_id=? AND a.local_order=? AND a.source_generation=? AND a.subscription_id=? AND a.provider_message_id=? AND a.source_row_fingerprint=? AND a.direction='incoming' AND a.state='complete' AND json_extract(a.input,'$.imported')=0 AND json_extract(a.input,'$.sent_at_ms')=? AND COALESCE(json_extract(a.input,'$.source.provider_thread_id'),'')=? AND m.seen=0)"
        }
        PhoneReadTransport::Mms => {
            "SELECT EXISTS(SELECT 1 FROM mms_acquisitions a JOIN messages m ON m.id=a.message_id WHERE a.message_id=? AND a.local_order=? AND a.source_generation=? AND a.subscription_id=? AND a.provider_message_id=? AND a.direction='incoming' AND a.state='complete' AND json_extract(a.input,'$.imported')=0 AND json_extract(a.input,'$.observed_at_ms')=? AND COALESCE(json_extract(a.input,'$.source.provider_thread_id'),'')=? AND json_extract(a.input,'$.transaction_id') IS ? AND m.seen=0)"
        }
    };
    match candidate.transport {
        PhoneReadTransport::Sms => tx.query_row(
            sql,
            params![
                candidate.message_id.to_string(),
                candidate.local_order,
                row.source_generation,
                row.subscription_id,
                row.provider_message_id,
                row.source_row_fingerprint,
                row.provider_date_ms,
                row.provider_thread_id
            ],
            |result| result.get(0),
        ),
        PhoneReadTransport::Mms => tx.query_row(
            sql,
            params![
                candidate.message_id.to_string(),
                candidate.local_order,
                row.source_generation,
                row.subscription_id,
                row.provider_message_id,
                row.provider_date_ms,
                row.provider_thread_id,
                candidate.transaction_id
            ],
            |result| result.get(0),
        ),
    }
    .map_err(Into::into)
}

fn has_expired_effects(conn: &Connection, now_ms: i64) -> Result<bool, Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM phone_read_effects WHERE created_at_ms < ?)",
        params![now_ms.saturating_sub(PHONE_READ_EFFECT_TTL_MS)],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn retire_expired(tx: &rusqlite::Transaction<'_>, now_ms: i64) -> Result<(), Error> {
    tx.execute(
        "INSERT OR IGNORE INTO phone_read_effect_terminals(message_id) SELECT message_id FROM phone_read_effects WHERE created_at_ms < ?",
        params![now_ms.saturating_sub(PHONE_READ_EFFECT_TTL_MS)],
    )?;
    tx.execute(
        "DELETE FROM phone_read_effects WHERE created_at_ms < ?",
        params![now_ms.saturating_sub(PHONE_READ_EFFECT_TTL_MS)],
    )?;
    Ok(())
}

fn retire_effects(tx: &rusqlite::Transaction<'_>, message_ids: &[MessageId]) -> Result<(), Error> {
    for message_id in message_ids {
        tx.execute(
            "INSERT OR IGNORE INTO phone_read_effect_terminals(message_id) VALUES(?)",
            params![message_id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM phone_read_effects WHERE message_id=?",
            params![message_id.to_string()],
        )?;
    }
    Ok(())
}

fn rows_seen_tx(tx: &Connection, rows: &[ProviderRowRef]) -> Result<bool, Error> {
    let mut conversations = HashSet::new();
    for row in rows {
        let Some(conversation) = seen_row_conversation(tx, row)? else {
            return Ok(false);
        };
        if conversations.insert(conversation.clone()) && has_unseen_link_rcs(tx, &conversation)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn has_unseen_link_rcs(conn: &Connection, conversation: &str) -> Result<bool, Error> {
    conn.query_row(&unseen_link_rcs_sql(), [conversation], |result| {
        result.get(0)
    })
    .map_err(Into::into)
}

pub(crate) fn unseen_link_rcs_sql() -> String {
    format!(
        "SELECT EXISTS(
           SELECT 1 FROM messages unread
           JOIN ({}) lane ON lane.conversation_id=unread.conversation_id
           WHERE unread.effective_conversation_id=? AND unread.seen=0
             AND json_extract(unread.payload,'$.direction')='incoming'
             AND json_extract(unread.payload,'$.transport')='rcs')",
        crate::rcs_receive::LINK_OWNED_LANES
    )
}

const EFFECT_ACQUISITION_PREDICATE: &str = "a.direction='incoming' AND a.state='complete' AND json_extract(a.input,'$.imported')=0 AND json_extract(a.input,'$.sent_at_ms')>0 AND json_extract(a.input,'$.source.provider_thread_id') IS NOT NULL";

fn insert_phone_read_effect(
    conn: &Connection,
    message_id: MessageId,
    now_ms: i64,
) -> Result<(), Error> {
    conn.execute(
        &format!("INSERT OR IGNORE INTO phone_read_effects(message_id,source_generation,subscription_id,provider_message_id,provider_thread_id,provider_date_ms,source_row_fingerprint,created_at_ms) SELECT a.message_id,a.source_generation,a.subscription_id,a.provider_message_id,COALESCE(json_extract(a.input,'$.source.provider_thread_id'),''),json_extract(a.input,'$.sent_at_ms'),a.source_row_fingerprint,? FROM sms_acquisitions a WHERE a.message_id=? AND {EFFECT_ACQUISITION_PREDICATE} AND NOT EXISTS(SELECT 1 FROM phone_read_effect_terminals t WHERE t.message_id=a.message_id)"),
        params![now_ms, message_id.to_string()],
    )?;
    Ok(())
}

fn row_seen(conn: &Connection, row: &ProviderRowRef) -> Result<bool, Error> {
    Ok(seen_row_conversation(conn, row)?.is_some())
}

fn seen_row_conversation(conn: &Connection, row: &ProviderRowRef) -> Result<Option<String>, Error> {
    conn.query_row(
        "SELECT m.effective_conversation_id FROM sms_acquisitions a JOIN messages m ON m.id=a.message_id WHERE a.source_generation=? AND a.subscription_id=? AND a.provider_message_id=? AND a.source_row_fingerprint=? AND a.direction='incoming' AND a.state='complete' AND json_extract(a.input,'$.imported')=0 AND json_extract(a.input,'$.sent_at_ms')=? AND COALESCE(json_extract(a.input,'$.source.provider_thread_id'),'')=? AND m.seen=1",
        params![row.source_generation, row.subscription_id, row.provider_message_id, row.source_row_fingerprint, row.provider_date_ms, row.provider_thread_id],
        |result| result.get(0),
    ).optional().map_err(Into::into)
}

#[derive(PartialEq, Eq)]
struct EffectScope<'a> {
    source_generation: &'a str,
    subscription_id: &'a str,
    provider_thread_id: &'a str,
}

impl<'a> From<&'a ProviderRowRef> for EffectScope<'a> {
    fn from(row: &'a ProviderRowRef) -> Self {
        Self {
            source_generation: &row.source_generation,
            subscription_id: &row.subscription_id,
            provider_thread_id: &row.provider_thread_id,
        }
    }
}

fn requested_effect_rows(
    tx: &Connection,
    message_ids: &[MessageId],
) -> Result<Option<Vec<ProviderRowRef>>, Error> {
    message_ids.iter().map(|message_id| {
        tx.query_row(
            "SELECT source_generation,subscription_id,provider_message_id,provider_thread_id,provider_date_ms,source_row_fingerprint FROM phone_read_effects WHERE message_id=?",
            params![message_id.to_string()],
            |row| Ok(ProviderRowRef { source_generation: row.get(0)?, subscription_id: row.get(1)?, provider_message_id: row.get(2)?, provider_thread_id: row.get(3)?, provider_date_ms: row.get(4)?, source_row_fingerprint: row.get(5)? }),
        ).optional().map_err(Into::into)
    }).collect()
}

fn unique_ids(message_ids: &[MessageId]) -> bool {
    let mut unique = HashSet::with_capacity(message_ids.len());
    message_ids
        .iter()
        .all(|message_id| unique.insert(*message_id))
}
