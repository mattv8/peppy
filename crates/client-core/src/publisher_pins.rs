use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt,
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;
use uuid::Uuid;

const MAX_RESOLVES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Blocker {
    Plugin(String),
    Vault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Decision {
    plugin_id: String,
    parent: Option<Uuid>,
    resolves: Vec<Uuid>,
    action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
enum Action {
    Approve {
        source: String,
        signer: [u8; 32],
        archive_sha256: [u8; 32],
    },
    Revoke,
}

pub(crate) fn as_blocker(decision: Result<Decision, Blocker>) -> Blocker {
    match decision {
        Ok(decision) => Blocker::Plugin(decision.plugin_id),
        Err(blocker) => blocker,
    }
}

pub(crate) fn initialize(conn: &rusqlite::Connection) -> Result<(), crate::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS publisher_pin_observations(
            cursor INTEGER NOT NULL, envelope_id TEXT NOT NULL,
            producer_device_id TEXT NOT NULL, key_epoch INTEGER NOT NULL, wire_hash BLOB NOT NULL,
            plugin_id TEXT, decision TEXT, blocked INTEGER NOT NULL,
            PRIMARY KEY(cursor,envelope_id)
         );
         CREATE INDEX IF NOT EXISTS publisher_pin_observations_id ON publisher_pin_observations(envelope_id);
         CREATE TABLE IF NOT EXISTS publisher_pin_replay_conflict(
            id INTEGER PRIMARY KEY CHECK(id=1), cursor INTEGER NOT NULL,
            incumbent_id TEXT, incumbent_producer TEXT, incumbent_epoch INTEGER,
            incumbent_hash BLOB NOT NULL,
            incoming_id TEXT, incoming_producer TEXT, incoming_epoch INTEGER,
            incoming_hash BLOB NOT NULL
         );",
    )?;
    Ok(())
}

// This is unauthenticated transport evidence, not a publisher decision.
pub(crate) struct ReplayConflict {
    cursor: i64,
    incumbent: Option<peppy_protocol::Envelope>,
    incoming: Option<peppy_protocol::Envelope>,
    incumbent_hash: Vec<u8>,
    incoming_hash: Vec<u8>,
}

impl ReplayConflict {
    pub(crate) fn new(cursor: i64, incumbent: &[u8], incoming: &[u8]) -> Option<Self> {
        use sha2::{Digest, Sha256};
        if incumbent == incoming {
            return None;
        }
        let left = crate::parse_wire(incumbent);
        let right = crate::parse_wire(incoming);
        let marked = |envelope: &Option<peppy_protocol::Envelope>| {
            envelope
                .as_ref()
                .and_then(|e| e.origin_tag.as_ref())
                .is_some_and(peppy_protocol::is_publisher_pin_origin_tag)
        };
        if !marked(&left) && !marked(&right) {
            return None;
        }
        Some(Self {
            cursor,
            incumbent: left,
            incoming: right,
            incumbent_hash: Sha256::digest(incumbent).to_vec(),
            incoming_hash: Sha256::digest(incoming).to_vec(),
        })
    }

    pub(crate) fn persist(&self, conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        use rusqlite::params;
        conn.execute(
            "INSERT OR IGNORE INTO publisher_pin_replay_conflict VALUES(1,?,?,?,?,?,?,?,?,?)",
            params![
                self.cursor,
                self.incumbent.as_ref().map(|e| e.envelope_id.to_string()),
                self.incumbent
                    .as_ref()
                    .map(|e| e.producer_device_id.to_string()),
                self.incumbent.as_ref().map(|e| e.key_epoch),
                self.incumbent_hash,
                self.incoming.as_ref().map(|e| e.envelope_id.to_string()),
                self.incoming
                    .as_ref()
                    .map(|e| e.producer_device_id.to_string()),
                self.incoming.as_ref().map(|e| e.key_epoch),
                self.incoming_hash,
            ],
        )?;
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct ObservationIdentity {
    cursor: i64,
    envelope_id: String,
    producer: String,
    key_epoch: u32,
    wire_hash: Vec<u8>,
    plugin_id: Option<String>,
    decision: Option<String>,
    blocked: bool,
}

pub(crate) fn stage(
    conn: &rusqlite::Connection,
    cursor: i64,
    envelope: &peppy_protocol::Envelope,
    result: Result<Decision, Blocker>,
) -> Result<(), crate::Error> {
    use rusqlite::params;
    use sha2::{Digest, Sha256};
    let (plugin, decision, blocked) = match result {
        Ok(value) => (
            Some(value.plugin_id.clone()),
            Some(serde_json::to_string(&value).map_err(|_| crate::Error::Database)?),
            false,
        ),
        Err(Blocker::Plugin(id)) => (Some(id), None, true),
        Err(Blocker::Vault) => (None, None, true),
    };
    let id = envelope.envelope_id.to_string();
    let producer = envelope.producer_device_id.to_string();
    let wire_hash =
        Sha256::digest(serde_json::to_vec(envelope).map_err(|_| crate::Error::Database)?).to_vec();
    let candidate = ObservationIdentity {
        cursor,
        envelope_id: id.clone(),
        producer: producer.clone(),
        key_epoch: envelope.key_epoch,
        wire_hash: wire_hash.clone(),
        plugin_id: plugin.clone(),
        decision: decision.clone(),
        blocked,
    };
    let existing: Vec<ObservationIdentity> = conn
        .prepare("SELECT cursor,envelope_id,producer_device_id,key_epoch,wire_hash,plugin_id,decision,blocked FROM publisher_pin_observations WHERE cursor=?1 OR envelope_id=?2")?
        .query_map(params![cursor, id], |r| Ok(ObservationIdentity {
            cursor: r.get(0)?, envelope_id: r.get(1)?, producer: r.get(2)?,
            key_epoch: r.get(3)?, wire_hash: r.get(4)?, plugin_id: r.get(5)?,
            decision: r.get(6)?, blocked: r.get(7)?,
        }))?
        .collect::<Result<_, _>>()?;
    if existing.len() == 1 && existing[0] == candidate {
        return Ok(());
    }
    if !existing.is_empty() {
        conn.execute("UPDATE publisher_pin_observations SET plugin_id=NULL,decision=NULL,blocked=1 WHERE cursor=?1 OR envelope_id=?2", params![cursor, id])?;
        conn.execute("INSERT OR IGNORE INTO publisher_pin_observations(cursor,envelope_id,producer_device_id,key_epoch,wire_hash,plugin_id,decision,blocked) VALUES(?1,?2,?3,?4,?5,NULL,NULL,1)", params![cursor, id, producer, envelope.key_epoch, wire_hash])?;
    } else {
        conn.execute("INSERT INTO publisher_pin_observations(cursor,envelope_id,producer_device_id,key_epoch,wire_hash,plugin_id,decision,blocked) VALUES(?,?,?,?,?,?,?,?)", params![cursor, id, producer, envelope.key_epoch, wire_hash, plugin, decision, blocked])?;
    }
    Ok(())
}

// Keep duplicates visible while still discovering an unambiguous plugin scope.
struct Object<'a> {
    fields: BTreeMap<String, &'a RawValue>,
    duplicate: bool,
    duplicate_plugin: bool,
}

impl<'de> Deserialize<'de> for Object<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = Object<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with unique fields")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = BTreeMap::new();
                let mut duplicate = false;
                let mut duplicate_plugin = false;
                while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
                    match fields.entry(key) {
                        Entry::Occupied(entry) => {
                            duplicate = true;
                            duplicate_plugin |= entry.key() == "plugin_id";
                        }
                        Entry::Vacant(entry) => {
                            entry.insert(value);
                        }
                    }
                }
                Ok(Object {
                    fields,
                    duplicate,
                    duplicate_plugin,
                })
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

fn field<'a, T: Deserialize<'a>>(
    fields: &mut BTreeMap<String, &'a RawValue>,
    name: &str,
) -> Result<T, ()> {
    serde_json::from_str(fields.remove(name).ok_or(())?.get()).map_err(|_| ())
}

fn canonical_uuid(s: &str) -> Result<Uuid, ()> {
    let id = Uuid::parse_str(s).map_err(|_| ())?;
    if id.is_nil() || id.to_string() != s {
        return Err(());
    }
    Ok(id)
}

fn digest(s: &str) -> Result<[u8; 32], ()> {
    if s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(());
    }
    let mut result = [0; 32];
    for (i, pair) in s.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let nibble = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
        result[i] = nibble(pair[0]) * 16 + nibble(pair[1]);
    }
    Ok(result)
}

pub(crate) fn decode(bytes: &[u8], decision_id: &str) -> Result<Decision, Blocker> {
    let object: Object<'_> = serde_json::from_slice(bytes).map_err(|_| Blocker::Vault)?;
    let fields = object.fields;
    let scope = fields
        .get("plugin_id")
        .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        .filter(|id| {
            !object.duplicate_plugin
                && peppy_plugin_identity::valid_plugin_id(id)
                && !crate::is_bundled_first_party_plugin(id)
        })
        .map_or(Blocker::Vault, Blocker::Plugin);
    if object.duplicate {
        return Err(scope);
    }
    decode_fields(fields, decision_id).map_err(|_| scope)
}

fn decode_fields(
    mut fields: BTreeMap<String, &RawValue>,
    decision_id: &str,
) -> Result<Decision, ()> {
    let own = canonical_uuid(decision_id)?;
    let kind: String = field(&mut fields, "kind")?;
    let version: u64 = field(&mut fields, "version")?;
    let plugin_id: String = field(&mut fields, "plugin_id")?;
    let parent: Option<String> = field(&mut fields, "parent")?;
    let resolves: Vec<String> = field(&mut fields, "resolves")?;
    let decision_object: Object<'_> = field(&mut fields, "decision")?;
    if decision_object.duplicate {
        return Err(());
    }
    let mut decision = decision_object.fields;
    if kind != "publisher_pin"
        || version != 1
        || !fields.is_empty()
        || !peppy_plugin_identity::valid_plugin_id(&plugin_id)
        || crate::is_bundled_first_party_plugin(&plugin_id)
    {
        return Err(());
    }
    let parent = parent.as_deref().map(canonical_uuid).transpose()?;
    let resolves: Vec<Uuid> = resolves
        .iter()
        .map(|s| canonical_uuid(s))
        .collect::<Result<_, _>>()?;
    if parent == Some(own)
        || resolves.len() > MAX_RESOLVES
        || resolves.contains(&own)
        || resolves
            .windows(2)
            .any(|pair| pair[0].as_bytes() >= pair[1].as_bytes())
    {
        return Err(());
    }
    let action: String = field(&mut decision, "action")?;
    let action = match action.as_str() {
        "revoke" => Action::Revoke,
        "approve" => {
            let source: String = field(&mut decision, "source")?;
            let signer: String = field(&mut decision, "signer")?;
            let archive: String = field(&mut decision, "archive_sha256")?;
            if !peppy_plugin_identity::is_canonical_pin_source(&source) {
                return Err(());
            }
            Action::Approve {
                source,
                signer: digest(&signer)?,
                archive_sha256: digest(&archive)?,
            }
        }
        _ => return Err(()),
    };
    if !decision.is_empty() {
        return Err(());
    }
    Ok(Decision {
        plugin_id,
        parent,
        resolves,
        action,
    })
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fold {
    Empty,
    Head(Uuid),
    Conflicted,
    Blocked,
}

#[cfg(test)]
struct Record {
    cursor: u64,
    id: Uuid,
    decision: Result<Decision, Blocker>,
}

#[cfg(test)]
fn fold(mut records: Vec<Record>) -> Fold {
    if records.len() > 256 {
        return Fold::Blocked;
    }
    records.sort_by_key(|record| record.cursor);
    let mut seen = BTreeMap::new();
    let mut conflicts = std::collections::BTreeSet::new();
    let mut head = None;
    let mut previous_cursor = 0;
    for record in records {
        if let Some((cursor, decision)) = seen.get(&record.id) {
            if *cursor == record.cursor && *decision == record.decision {
                continue;
            }
            return Fold::Blocked;
        }
        if record.cursor <= previous_cursor {
            return Fold::Blocked;
        }
        previous_cursor = record.cursor;
        seen.insert(record.id, (record.cursor, record.decision.clone()));
        let Ok(decision) = record.decision else {
            return Fold::Blocked;
        };
        if decision
            .parent
            .is_some_and(|id| !seen.contains_key(&id) || id == record.id)
        {
            return Fold::Blocked;
        }
        let resolution: std::collections::BTreeSet<_> = decision.resolves.into_iter().collect();
        if head.is_none()
            && decision.parent.is_none()
            && resolution.is_empty()
            && matches!(decision.action, Action::Approve { .. })
        {
            head = Some(record.id);
        } else if head.is_some() && decision.parent == head && resolution == conflicts {
            conflicts.clear();
            head = Some(record.id);
        } else {
            conflicts.insert(record.id);
            if conflicts.len() > MAX_RESOLVES {
                return Fold::Blocked;
            }
        }
    }
    if !conflicts.is_empty() {
        Fold::Conflicted
    } else if let Some(head) = head {
        Fold::Head(head)
    } else {
        Fold::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    #[test]
    fn own_marked_echo_is_observed_only_after_authenticated_apply() {
        use crate::*;
        use peppy_crypto::{create_vault_check_header, derive_root_key};
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let body = br#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#;
        for (snapshot, accepted_first) in [(false, false), (true, false), (false, true)] {
            let config = ClientConfig {
                database_path: dir.path().join(format!("{snapshot}-{accepted_first}.db")),
                vault_id,
                device_id: DeviceId::new(),
            };
            let client = Client::open(config.clone(), DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
            client
                .unlock(&profile, &header, "correct horse battery staple")
                .unwrap();
            let mut envelope = Envelope {
                owner_only: false,
                protocol_version: PROTOCOL_VERSION,
                envelope_id: EnvelopeId::new(),
                command_id: None,
                vault_id,
                producer_device_id: config.device_id,
                producer_sequence: SourceSequence(1),
                key_epoch: 1,
                crypto_suite: profile.crypto_suite,
                profile_fingerprint: profile.fingerprint().unwrap(),
                purpose: EnvelopePurpose::Event,
                route: None,
                compaction: None,
                origin_tag: None,
                ciphertext: vec![],
            };
            envelope.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
                envelope.envelope_id,
            ));
            envelope.ciphertext =
                seal_frame(&encrypt(&event_key, &envelope.aad_bytes().unwrap(), body).unwrap());
            {
                let store = client.lock().unwrap();
                store.conn.execute(
                    "INSERT INTO outbox(seq,envelope_id,purpose,state,wire) VALUES(10001,?,'event','queued',?)",
                    rusqlite::params![envelope.envelope_id.to_string(), typed_wire(&envelope).unwrap()],
                ).unwrap();
            }
            let count = |client: &Client| -> i64 {
                client
                    .lock()
                    .unwrap()
                    .conn
                    .query_row("SELECT count(*) FROM publisher_pin_observations", [], |r| {
                        r.get(0)
                    })
                    .unwrap()
            };
            assert_eq!(count(&client), 0);
            if accepted_first {
                client.ack_outbox(envelope.envelope_id).unwrap();
                let store = client.lock().unwrap();
                let state: String = store
                    .conn
                    .query_row("SELECT state FROM outbox WHERE seq=10001", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(state, "acknowledged");
                drop(store);
                assert_eq!(count(&client), 0);
            }
            if snapshot {
                let generation = client
                    .begin_snapshot(Cursor(1), 1, SnapshotPurpose::Resync)
                    .unwrap()
                    .generation;
                client
                    .append_snapshot_page(
                        generation,
                        &[SnapshotRecord {
                            cursor: Cursor(1),
                            envelope: envelope.clone(),
                        }],
                    )
                    .unwrap();
                assert_eq!(count(&client), 0);
                client.finish_snapshot(generation).unwrap();
            } else {
                assert!(matches!(
                    client.ingest(&envelope, Cursor(1)),
                    Ok(IngestResult::Journaled)
                ));
            }
            assert_eq!(count(&client), 0);
            assert_eq!(client.apply_pending(10).unwrap().applied, 1);
            assert_eq!(count(&client), 1);
            {
                let store = client.lock().unwrap();
                let (blocked, plugin, decision): (bool, String, String) = store.conn.query_row(
                    "SELECT blocked,plugin_id,decision FROM publisher_pin_observations WHERE cursor=1 AND envelope_id=?",
                    [envelope.envelope_id.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).unwrap();
                assert!(!blocked);
                assert_eq!(plugin, "com.example.plugin");
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&decision).unwrap(),
                    serde_json::json!({"plugin_id":"com.example.plugin","parent":null,"resolves":[],"action":"Revoke"})
                );
            }
            assert!(matches!(
                client.ingest(&envelope, Cursor(2)),
                Ok(IngestResult::Duplicate)
            ));
            let add = |seq: i64, item: &Envelope| {
                let store = client.lock().unwrap();
                store.conn.execute("INSERT INTO outbox(seq,envelope_id,purpose,state,wire) VALUES(?,?,'event','queued',?)",
                    rusqlite::params![10000 + seq, item.envelope_id.to_string(), typed_wire(item).unwrap()]).unwrap();
            };
            let mut ordinary = envelope.clone();
            ordinary.envelope_id = EnvelopeId::new();
            ordinary.producer_sequence = SourceSequence(3);
            ordinary.origin_tag = None;
            add(3, &ordinary);
            assert!(matches!(
                client.ingest(&ordinary, Cursor(3)),
                Ok(IngestResult::Duplicate)
            ));
            {
                let store = client.lock().unwrap();
                let state: String = store
                    .conn
                    .query_row("SELECT state FROM outbox WHERE seq=10003", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(state, "acknowledged");
            }
            let mut conflict = envelope.clone();
            conflict.envelope_id = EnvelopeId::new();
            conflict.producer_sequence = SourceSequence(4);
            conflict.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
                conflict.envelope_id,
            ));
            add(4, &conflict);
            let mut changed_marker = conflict.clone();
            changed_marker.origin_tag = None;
            assert!(matches!(
                client.ingest(&changed_marker, Cursor(4)),
                Ok(IngestResult::Quarantined(
                    QuarantineReason::EnvelopeConflict
                ))
            ));
            let mut changed_cipher = conflict.clone();
            changed_cipher.ciphertext.push(1);
            assert!(matches!(
                client.ingest(&changed_cipher, Cursor(5)),
                Ok(IngestResult::Quarantined(
                    QuarantineReason::EnvelopeConflict
                ))
            ));
            {
                let store = client.lock().unwrap();
                let state: String = store
                    .conn
                    .query_row("SELECT state FROM outbox WHERE seq=10004", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(state, "queued");
            }
            let mut wrong_id = envelope.clone();
            wrong_id.envelope_id = EnvelopeId::new();
            wrong_id.producer_sequence = SourceSequence(6);
            add(6, &wrong_id);
            assert!(matches!(
                client.ingest(&wrong_id, Cursor(6)),
                Ok(IngestResult::Duplicate)
            ));
            let mut wrong_producer = envelope.clone();
            wrong_producer.envelope_id = EnvelopeId::new();
            wrong_producer.producer_sequence = SourceSequence(7);
            wrong_producer.producer_device_id = DeviceId::new();
            wrong_producer.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
                wrong_producer.envelope_id,
            ));
            add(7, &wrong_producer);
            assert!(matches!(
                client.ingest(&wrong_producer, Cursor(7)),
                Ok(IngestResult::Duplicate)
            ));
            let mut bad_auth = envelope.clone();
            bad_auth.envelope_id = EnvelopeId::new();
            bad_auth.producer_sequence = SourceSequence(8);
            bad_auth.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
                bad_auth.envelope_id,
            ));
            *bad_auth.ciphertext.last_mut().unwrap() ^= 1;
            add(8, &bad_auth);
            assert!(matches!(
                client.ingest(&bad_auth, Cursor(8)),
                Ok(IngestResult::Journaled)
            ));
            assert_eq!(client.apply_pending(10).unwrap().quarantined, 1);
            assert_eq!(count(&client), 1);
            {
                let store = client.lock().unwrap();
                let conflicts: i64 = store
                    .conn
                    .query_row("SELECT count(*) FROM outbox_conflicts", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(conflicts, 1);
            }
            drop(client);
            let reopened = Client::open(config, DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
            assert_eq!(count(&reopened), 1);
            let store = reopened.lock().unwrap();
            let state: String = store
                .conn
                .query_row("SELECT state FROM outbox WHERE seq=10001", [], |r| r.get(0))
                .unwrap();
            assert_eq!(state, "acknowledged");
        }
    }

    #[test]
    fn replay_conflict_evidence_survives_batch_rollback_and_reopen() {
        use crate::*;
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let config = ClientConfig {
            database_path: dir.path().join("conflict.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config.clone(), DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        let mut incumbent = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: DeviceId::new(),
            producer_sequence: SourceSequence(2),
            key_epoch: 1,
            crypto_suite: 1,
            profile_fingerprint: KeyProfile::new(vault_id.0, 1)
                .unwrap()
                .fingerprint()
                .unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction: None,
            origin_tag: None,
            ciphertext: vec![1],
        };
        incumbent.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
            incumbent.envelope_id,
        ));
        client.ingest(&incumbent, Cursor(2)).unwrap();
        assert!(matches!(
            client.ingest(&incumbent, Cursor(2)),
            Ok(IngestResult::Duplicate)
        ));
        let mut plain = incumbent.clone();
        plain.origin_tag = None;
        plain.envelope_id = EnvelopeId::new();
        client.ingest(&plain, Cursor(3)).unwrap();
        let mut other = plain.clone();
        other.ciphertext.push(2);
        assert!(matches!(
            client.ingest(&other, Cursor(3)),
            Err(Error::Conflict)
        ));
        {
            let store = client.lock().unwrap();
            let count: i64 = store
                .conn
                .query_row(
                    "SELECT count(*) FROM publisher_pin_replay_conflict",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 0);
        }
        let mut incoming = incumbent.clone();
        incoming.origin_tag = None;
        let marked_wire = serde_json::to_vec(&incumbent).unwrap();
        let plain_wire = serde_json::to_vec(&incoming).unwrap();
        assert!(ReplayConflict::new(2, &plain_wire, &marked_wire).is_some());
        assert!(ReplayConflict::new(2, &marked_wire, &marked_wire).is_none());
        assert!(ReplayConflict::new(2, &plain_wire, &plain_wire).is_none());
        let mut ordinary = incoming.clone();
        ordinary.envelope_id = EnvelopeId::new();
        ordinary.producer_sequence = SourceSequence(1);
        assert!(ordinary.validate().is_ok());
        {
            let mut guard = client.lock().unwrap();
            let (conn, ctx) = guard.parts();
            let wire = serde_json::to_vec(&ordinary).unwrap();
            assert!(matches!(
                classify(conn, &ctx, 1, &wire, Some(&ordinary)),
                Ok(IngestResult::Journaled)
            ));
        }
        let records = [
            RawReplayRecord {
                cursor: Cursor(1),
                envelope_json: serde_json::to_vec(&ordinary).unwrap(),
            },
            RawReplayRecord {
                cursor: Cursor(2),
                envelope_json: serde_json::to_vec(&incoming).unwrap(),
            },
        ];
        assert!(matches!(
            client.ingest_raw_batch(&records),
            Err(Error::Conflict)
        ));
        drop(client);
        let client = Client::open(config, DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        let store = client.lock().unwrap();
        let cursor: i64 = store
            .conn
            .query_row(
                "SELECT cursor FROM publisher_pin_replay_conflict WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cursor, 2);
        let count: i64 = store
            .conn
            .query_row("SELECT count(*) FROM journal WHERE cursor=1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
        let identities: (String, String, Vec<u8>, Vec<u8>) = store.conn.query_row(
            "SELECT incumbent_id,incoming_id,incumbent_hash,incoming_hash FROM publisher_pin_replay_conflict",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
        assert_eq!(identities.0, incumbent.envelope_id.to_string());
        assert_eq!(identities.1, incoming.envelope_id.to_string());
        assert_ne!(identities.2, identities.3);
        drop(store);
        assert!(matches!(
            client.ingest_raw_batch(&records),
            Err(Error::Conflict)
        ));
        let mut later = incumbent.clone();
        later.envelope_id = EnvelopeId::new();
        later.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(later.envelope_id));
        client.ingest(&later, Cursor(4)).unwrap();
        later.ciphertext.push(3);
        assert!(matches!(
            client.ingest(&later, Cursor(4)),
            Err(Error::Conflict)
        ));
        let store = client.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_replay_conflict",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let first: (i64, Vec<u8>, Vec<u8>) = store
            .conn
            .query_row(
                "SELECT cursor,incumbent_hash,incoming_hash FROM publisher_pin_replay_conflict",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(first, (2, identities.2, identities.3));
        drop(store);

        let make_client = |name: &str| {
            Client::open(
                ClientConfig {
                    database_path: dir.path().join(name),
                    vault_id,
                    device_id: DeviceId::new(),
                },
                DatabaseKey::new(&[9; 32]).unwrap(),
            )
            .unwrap()
        };
        let published = make_client("published.db");
        let failed_witness = make_client("failed-witness.db");
        failed_witness.ingest(&incumbent, Cursor(2)).unwrap();
        {
            let store = failed_witness.lock().unwrap();
            store.conn.execute_batch("CREATE TRIGGER reject_pin_witness BEFORE INSERT ON publisher_pin_replay_conflict BEGIN SELECT RAISE(FAIL, 'test'); END;").unwrap();
        }
        crate::database_fault::take_database_fault();
        assert!(matches!(
            failed_witness.ingest(&incoming, Cursor(2)),
            Err(Error::Database)
        ));
        let fault = crate::database_fault::take_database_fault().unwrap();
        assert_eq!(
            fault.site,
            crate::database_fault::database_fault_site("lib.rs")
        );
        assert_eq!(
            fault.kind,
            crate::database_fault::DatabaseFaultKind::SqliteFailure
        );
        assert!(matches!(
            failed_witness.ingest_raw_batch(&records),
            Err(Error::Database)
        ));
        let batch_fault = crate::database_fault::take_database_fault().unwrap();
        assert_eq!(batch_fault.site, fault.site);
        assert_ne!(batch_fault.line, fault.line);
        let failed_snapshot = make_client("failed-snapshot-witness.db");
        failed_snapshot.ingest(&incumbent, Cursor(2)).unwrap();
        let failed_generation = failed_snapshot
            .begin_snapshot(Cursor(2), 1, SnapshotPurpose::Resync)
            .unwrap()
            .generation;
        {
            let store = failed_snapshot.lock().unwrap();
            store.conn.execute_batch("CREATE TRIGGER reject_pin_witness BEFORE INSERT ON publisher_pin_replay_conflict BEGIN SELECT RAISE(FAIL, 'test'); END;").unwrap();
        }
        assert!(matches!(
            failed_snapshot.append_snapshot_page(
                failed_generation,
                &[SnapshotRecord {
                    cursor: Cursor(2),
                    envelope: incoming.clone()
                }]
            ),
            Err(Error::Database)
        ));
        let snapshot_fault = crate::database_fault::take_database_fault().unwrap();
        assert_eq!(snapshot_fault.site, fault.site);
        assert_ne!(snapshot_fault.line, fault.line);
        assert_ne!(snapshot_fault.line, batch_fault.line);
        let generation = published
            .begin_snapshot(Cursor(2), 1, SnapshotPurpose::Resync)
            .unwrap()
            .generation;
        published
            .append_snapshot_page(
                generation,
                &[SnapshotRecord {
                    cursor: Cursor(2),
                    envelope: incumbent.clone(),
                }],
            )
            .unwrap();
        published.finish_snapshot(generation).unwrap();
        assert!(matches!(
            published.ingest(&incoming, Cursor(2)),
            Err(Error::Conflict)
        ));
        let store = published.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_replay_conflict",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        drop(store);

        let staging = make_client("staging.db");
        let generation = staging
            .begin_snapshot(Cursor(2), 1, SnapshotPurpose::Resync)
            .unwrap()
            .generation;
        staging
            .append_snapshot_page(
                generation,
                &[SnapshotRecord {
                    cursor: Cursor(2),
                    envelope: incumbent.clone(),
                }],
            )
            .unwrap();
        assert!(staging.ingest(&incoming, Cursor(2)).is_ok());
        let store = staging.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_replay_conflict",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        drop(store);

        let out_of_range = make_client("out-of-range.db");
        out_of_range
            .ingest(&incumbent, Cursor(i64::MAX as u64))
            .unwrap();
        let generation = out_of_range
            .begin_snapshot(Cursor(i64::MAX as u64), 1, SnapshotPurpose::Resync)
            .unwrap()
            .generation;
        assert!(matches!(
            out_of_range.append_snapshot_page(
                generation,
                &[SnapshotRecord {
                    cursor: Cursor(i64::MAX as u64 + 1),
                    envelope: incoming.clone(),
                }]
            ),
            Err(Error::SnapshotMismatch)
        ));
        let store = out_of_range.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_replay_conflict",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        let state: String = store
            .conn
            .query_row(
                "SELECT state FROM snapshot_generations WHERE generation=?",
                [generation],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "failed");
        drop(store);

        let snapshot = make_client("snapshot-conflict.db");
        snapshot.ingest(&incumbent, Cursor(2)).unwrap();
        let generation = snapshot
            .begin_snapshot(Cursor(2), 1, SnapshotPurpose::Resync)
            .unwrap()
            .generation;
        assert!(matches!(
            snapshot.append_snapshot_page(
                generation,
                &[SnapshotRecord {
                    cursor: Cursor(2),
                    envelope: incoming
                }]
            ),
            Err(Error::SnapshotMismatch)
        ));
        let store = snapshot.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_replay_conflict",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);

        let manifest = make_client("manifest.db");
        manifest.ingest(&incumbent, Cursor(2)).unwrap();
        let generation = manifest
            .begin_snapshot_with_manifest(Cursor(2), 1, None)
            .unwrap()
            .generation;
        let progress = manifest
            .append_snapshot_manifest(
                generation,
                &[SnapshotManifestEntry {
                    cursor: Cursor(2),
                    digest: incumbent.wire_digest().unwrap(),
                    has_compaction: false,
                    has_origin_tag: true,
                }],
            )
            .unwrap();
        assert_eq!(progress.missing, 1);
        let store = manifest.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_replay_conflict",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn malformed_decisions_report_unambiguous_blocker_scope() {
        let body = r#"{"kind":"publisher_pin","version":2,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#;
        let plugin = Blocker::Plugin("com.example.plugin".into());
        assert_eq!(decode(body.as_bytes(), ID), Err(plugin.clone()));
        let nested = body.replace("\"version\":2", "\"version\":1").replace(
            "\"action\":\"revoke\"",
            "\"action\":\"revoke\",\"action\":\"revoke\"",
        );
        assert_eq!(decode(nested.as_bytes(), ID), Err(plugin.clone()));
        for duplicate in [
            body.replace("\"version\":2", "\"version\":2,\"version\":1"),
            body.replace(
                "\"kind\":\"publisher_pin\"",
                "\"kind\":\"publisher_pin\",\"kind\":\"publisher_pin\"",
            ),
            body.replace("\"version\":2", "\"version\":2,\"\\u0076ersion\":2"),
        ] {
            assert_eq!(
                decode(duplicate.as_bytes(), ID),
                Err(plugin.clone()),
                "{duplicate}"
            );
        }
        for invalid in [
            body.replace("\"plugin_id\":\"com.example.plugin\",", ""),
            body.replace("com.example.plugin", "pro.peppy.whatsapp"),
            body.replace("com.example.plugin", "Invalid.ID"),
            body.replace(
                "\"plugin_id\":\"com.example.plugin\"",
                "\"plugin_id\":\"com.example.plugin\",\"plugin_id\":\"com.example.plugin\"",
            ),
            body.replace(
                "\"plugin_id\":\"com.example.plugin\"",
                "\"plugin_id\":\"com.example.plugin\",\"\\u0070lugin_id\":\"com.other.plugin\"",
            ),
            body.replace("\"plugin_id\":\"com.example.plugin\"", "\"plugin_id\":42"),
            "[]".into(),
            "{\"plugin_id\":\"com.example.plugin\"".into(),
        ] {
            assert_eq!(
                decode(invalid.as_bytes(), ID),
                Err(Blocker::Vault),
                "{invalid}"
            );
        }
    }

    #[test]
    fn strict_decision_rejects_duplicate_fields_and_non_objects() {
        let valid = br#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#;
        assert!(decode(valid, ID).is_ok());
        let duplicate = br#"{"kind":"publisher_pin","kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#;
        assert!(decode(duplicate, ID).is_err());
        let nested = br#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke","action":"revoke"}}"#;
        assert!(decode(nested, ID).is_err());
        assert!(decode(b"[]", ID).is_err());
    }

    #[test]
    fn strict_decision_rejects_lossy_and_unsupported_shapes() {
        let template = r#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#;
        for invalid in [
            template.replace("\"version\":1", "\"version\":2"),
            template.replace("\"version\":1", "\"version\":1.0"),
            template.replace(
                "\"plugin_id\":\"com.example.plugin\"",
                "\"plugin_id\":\"pro.peppy.whatsapp\"",
            ),
            template.replace("\"parent\":null,", ""),
            template.replace("\"parent\":null", &format!("\"parent\":\"{ID}\"")),
            template.replace("\"resolves\":[]", &format!("\"resolves\":[\"{ID}\"]")),
            template.replace(
                "\"action\":\"revoke\"",
                "\"action\":\"revoke\",\"source\":\"x\"",
            ),
            template.replace("\"action\":\"revoke\"", "\"action\":\"future\""),
            template.replace(
                "\"kind\":\"publisher_pin\"",
                "\"kind\":\"publisher_pin\",\"extra\":null",
            ),
            template.replace(
                "\"decision\":{\"action\":\"revoke\"}",
                "\"decision\":[\"revoke\"]",
            ),
        ] {
            assert!(decode(invalid.as_bytes(), ID).is_err(), "{invalid}");
        }
    }

    #[test]
    fn approvals_require_exact_source_and_lowercase_digests() {
        let digest = "a".repeat(64);
        let payload = format!(
            r#"{{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{{"action":"approve","source":"https://github.com/Owner/Repo#package","signer":"{digest}","archive_sha256":"{digest}"}}}}"#
        );
        assert!(decode(payload.as_bytes(), ID).is_ok());
        let duplicate = payload.replace("\"version\":1", "\"version\":1,\"version\":1");
        assert_eq!(
            decode(duplicate.as_bytes(), ID),
            Err(Blocker::Plugin("com.example.plugin".into()))
        );
        for invalid in [
            payload.replace("Owner/Repo#package", "Owner/Repo.git#package"),
            payload.replace("Owner/Repo#package", "../Repo#package"),
            payload.replacen(&digest, &"A".repeat(64), 1),
            payload.replacen(&digest, &"a".repeat(63), 1),
        ] {
            assert!(decode(invalid.as_bytes(), ID).is_err(), "{invalid}");
        }
    }

    #[test]
    fn references_are_canonical_nonzero_and_strictly_ordered() {
        let template = r#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":REPLACE,"decision":{"action":"revoke"}}"#;
        let a = "00000000-0000-0000-0000-000000000002";
        let b = "00000000-0000-0000-0000-000000000003";
        assert!(
            decode(
                template
                    .replace("REPLACE", &format!("[\"{a}\",\"{b}\"]"))
                    .as_bytes(),
                ID
            )
            .is_ok()
        );
        for refs in [
            format!("[\"{b}\",\"{a}\"]"),
            format!("[\"{a}\",\"{a}\"]"),
            "[\"00000000-0000-0000-0000-000000000000\"]".into(),
            "[\"00000000-0000-0000-0000-00000000000A\"]".into(),
            format!(
                "[{}]",
                (2..=18)
                    .map(|n| format!("\"00000000-0000-0000-0000-{n:012x}\""))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        ] {
            assert!(
                decode(template.replace("REPLACE", &refs).as_bytes(), ID).is_err(),
                "{refs}"
            );
        }
    }

    #[test]
    fn fold_orders_cursors_and_requires_exact_conflict_resolution() {
        fn record(
            cursor: u64,
            id: u128,
            parent: Option<u128>,
            resolves: &[u128],
            revoke: bool,
        ) -> Record {
            Record {
                cursor,
                id: Uuid::from_u128(id),
                decision: Ok(Decision {
                    plugin_id: "com.example.plugin".into(),
                    parent: parent.map(Uuid::from_u128),
                    resolves: resolves.iter().copied().map(Uuid::from_u128).collect(),
                    action: if revoke {
                        Action::Revoke
                    } else {
                        Action::Approve {
                            source: "https://github.com/Owner/Repo#package".into(),
                            signer: [0; 32],
                            archive_sha256: [0; 32],
                        }
                    },
                }),
            }
        }
        assert_eq!(
            fold(vec![
                record(3, 3, Some(1), &[], true),
                record(1, 1, None, &[], false),
                record(2, 2, Some(1), &[], false)
            ]),
            Fold::Conflicted
        );
        assert_eq!(
            fold(vec![
                record(4, 4, Some(2), &[3], false),
                record(3, 3, Some(1), &[], true),
                record(1, 1, None, &[], false),
                record(2, 2, Some(1), &[], false)
            ]),
            Fold::Head(Uuid::from_u128(4))
        );
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(2, 2, Some(99), &[], false)
            ]),
            Fold::Blocked
        );
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(1, 2, Some(1), &[], false)
            ]),
            Fold::Blocked
        );
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(2, 1, Some(1), &[], false)
            ]),
            Fold::Blocked
        );
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(1, 1, None, &[], false)
            ]),
            Fold::Head(Uuid::from_u128(1))
        );
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(2, 2, Some(1), &[], true),
                record(3, 3, Some(2), &[], false)
            ]),
            Fold::Head(Uuid::from_u128(3))
        );
        assert_eq!(
            fold(
                (1..=257)
                    .map(|n| record(n, n as u128, None, &[], false))
                    .collect()
            ),
            Fold::Blocked
        );
        // Two concurrent proposals require both IDs; incomplete and redundant
        // resolutions become conflicts rather than advancing the head.
        for resolves in [&[3_u128][..], &[3_u128, 4, 99][..]] {
            assert_eq!(
                fold(vec![
                    record(1, 1, None, &[], false),
                    record(2, 2, Some(1), &[], false),
                    record(3, 3, Some(1), &[], false),
                    record(4, 4, Some(1), &[], true),
                    record(5, 5, Some(2), resolves, false),
                ]),
                Fold::Conflicted
            );
        }
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(2, 2, Some(1), &[], false),
                record(3, 3, Some(1), &[], false),
                record(4, 4, Some(2), &[3], false),
                record(5, 5, Some(4), &[3], false),
            ]),
            Fold::Conflicted
        );
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                record(2, 2, Some(1), &[], true),
                record(3, 3, Some(1), &[], false),
            ]),
            Fold::Conflicted
        );
        let mut conflicts = vec![
            record(1, 1, None, &[], false),
            record(2, 2, Some(1), &[], false),
        ];
        conflicts.extend((3..=18).map(|n| record(n, n as u128, Some(1), &[], false)));
        assert_eq!(fold(conflicts), Fold::Conflicted);
        let mut conflicts = vec![
            record(1, 1, None, &[], false),
            record(2, 2, Some(1), &[], false),
        ];
        conflicts.extend((3..=19).map(|n| record(n, n as u128, Some(1), &[], false)));
        assert_eq!(fold(conflicts), Fold::Blocked);
        let mut blocker = record(2, 2, Some(1), &[], false);
        blocker.decision = decode(br#"{"kind":"publisher_pin","version":2,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#, &blocker.id.to_string());
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                blocker,
                record(3, 3, Some(1), &[2], false),
            ]),
            Fold::Blocked
        );
        let mut vault_blocker = record(2, 2, Some(1), &[], false);
        vault_blocker.decision = Err(Blocker::Vault);
        assert_eq!(
            fold(vec![
                record(1, 1, None, &[], false),
                vault_blocker,
                record(3, 3, Some(1), &[2], false),
            ]),
            Fold::Blocked
        );
    }

    #[test]
    fn authenticated_marked_event_is_staged_by_ordinary_apply() {
        use crate::*;
        use peppy_crypto::{create_vault_check_header, derive_root_key};
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let event_key = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let config = ClientConfig {
            database_path: dir.path().join("pin.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config.clone(), DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id,
            producer_device_id: DeviceId::new(),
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
        envelope.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
            envelope.envelope_id,
        ));
        let digest = "a".repeat(64);
        let plain = format!(
            r#"{{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{{"action":"approve","source":"https://github.com/Owner/Repo#package","signer":"{digest}","archive_sha256":"{digest}"}}}}"#
        );
        envelope.ciphertext = seal_frame(
            &encrypt(&event_key, &envelope.aad_bytes().unwrap(), plain.as_bytes()).unwrap(),
        );
        client.ingest(&envelope, Cursor(1)).unwrap();
        drop(client);
        let client = Client::open(config.clone(), DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        assert_eq!(client.apply_pending(10).unwrap().applied, 1);
        let store = client.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row("SELECT count(*) FROM publisher_pin_observations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
        drop(store);

        for (cursor, content, marker) in [
            (
                2,
                r#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#,
                1,
            ),
            (
                3,
                r#"{"kind":"publisher_pin","version":2,"plugin_id":"com.example.plugin"}"#,
                1,
            ),
            (
                4,
                r#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#,
                0,
            ),
            (
                5,
                r#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#,
                2,
            ),
            (6, r#"{"kind":"future_event"}"#, 1),
            (7, r#"{"kind":"future_event"}"#, 0),
            (
                8,
                r#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#,
                3,
            ),
        ] {
            let mut event = envelope.clone();
            event.envelope_id = EnvelopeId::new();
            event.producer_sequence = SourceSequence(cursor);
            event.origin_tag = match marker {
                0 => None,
                2 => Some(peppy_protocol::publisher_pin_origin_tag(EnvelopeId::new())),
                _ => Some(peppy_protocol::publisher_pin_origin_tag(event.envelope_id)),
            };
            event.ciphertext = seal_frame(
                &encrypt(&event_key, &event.aad_bytes().unwrap(), content.as_bytes()).unwrap(),
            );
            if marker == 3 {
                *event.ciphertext.last_mut().unwrap() ^= 1;
            }
            client.ingest(&event, Cursor(cursor)).unwrap();
        }
        let report = client.apply_pending(20).unwrap();
        assert_eq!((report.applied, report.quarantined), (6, 1));
        let store = client.lock().unwrap();
        let rows: Vec<(i64, bool, Option<String>)> = store
            .conn
            .prepare(
                "SELECT cursor,blocked,plugin_id FROM publisher_pin_observations ORDER BY cursor",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (1, false, Some("com.example.plugin".into())),
                (2, false, Some("com.example.plugin".into())),
                (3, true, Some("com.example.plugin".into())),
                (4, true, Some("com.example.plugin".into())),
                (5, true, Some("com.example.plugin".into())),
                (6, true, None),
            ]
        );
        drop(store);
        let snapshot_client = Client::open(
            ClientConfig {
                database_path: dir.path().join("snapshot.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let mut forged_header = envelope.clone();
        forged_header.envelope_id = EnvelopeId::new();
        forged_header.producer_sequence = SourceSequence(2);
        forged_header.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
            forged_header.envelope_id,
        ));
        forged_header.ciphertext = seal_frame(
            &encrypt(
                &event_key,
                &forged_header.aad_bytes().unwrap(),
                plain.as_bytes(),
            )
            .unwrap(),
        );
        forged_header.compaction = Some(CompactionMetadata {
            key: vec![1; 32],
            terminal: false,
            supersedes: vec![],
            checkpoint: false,
        });
        let generation = snapshot_client
            .begin_snapshot_with_compaction(Cursor(2), 2, SnapshotPurpose::Restore, Some(1))
            .unwrap()
            .generation;
        snapshot_client
            .append_snapshot_page(
                generation,
                &[
                    SnapshotRecord {
                        cursor: Cursor(1),
                        envelope: envelope.clone(),
                    },
                    SnapshotRecord {
                        cursor: Cursor(2),
                        envelope: forged_header,
                    },
                ],
            )
            .unwrap();
        snapshot_client.finish_snapshot(generation).unwrap();
        let locked = snapshot_client.apply_pending(10).unwrap();
        assert_eq!(locked.applied, 0);
        snapshot_client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        snapshot_client.apply_pending(10).unwrap();
        let snapshot_store = snapshot_client.lock().unwrap();
        let count: i64 = snapshot_store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_observations WHERE cursor=1 AND blocked=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let blocked: i64 = snapshot_store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_observations WHERE cursor=2 AND blocked=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(blocked, 1);
        let retained: i64 = snapshot_store
            .conn
            .query_row(
                "SELECT count(*) FROM projection_retained WHERE cursor=2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(retained, 0);
        drop(snapshot_store);
        drop(client);
        let reopened = Client::open(config, DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        let store = reopened.lock().unwrap();
        let count: i64 = store
            .conn
            .query_row("SELECT count(*) FROM publisher_pin_observations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 6);
        let decoded = super::decode(plain.as_bytes(), &envelope.envelope_id.to_string());
        stage(&store.conn, 1, &envelope, decoded.clone()).unwrap();
        let unchanged: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_observations WHERE cursor=1 AND blocked=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unchanged, 1);
        let mut collision = envelope.clone();
        collision.envelope_id = EnvelopeId::new();
        stage(
            &store.conn,
            1,
            &collision,
            super::decode(plain.as_bytes(), &collision.envelope_id.to_string()),
        )
        .unwrap();
        let blocked: i64 = store.conn.query_row("SELECT count(*) FROM publisher_pin_observations WHERE cursor=1 AND blocked=1 AND plugin_id IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(blocked, 2);
        let mut differing_ciphertext = envelope.clone();
        differing_ciphertext.envelope_id = EnvelopeId::new();
        differing_ciphertext.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(
            differing_ciphertext.envelope_id,
        ));
        let value = super::decode(
            plain.as_bytes(),
            &differing_ciphertext.envelope_id.to_string(),
        );
        stage(&store.conn, 10, &differing_ciphertext, value.clone()).unwrap();
        *differing_ciphertext.ciphertext.last_mut().unwrap() ^= 1;
        stage(&store.conn, 10, &differing_ciphertext, value).unwrap();
        let blocked: bool = store
            .conn
            .query_row(
                "SELECT blocked FROM publisher_pin_observations WHERE cursor=10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(blocked);
        stage(&store.conn, 1, &envelope, decoded).unwrap();
        let blocked: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM publisher_pin_observations WHERE cursor=1 AND blocked=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(blocked, 2);
    }

    #[test]
    fn locked_epoch_stages_later_without_changing_cursor_order() {
        use crate::*;
        use peppy_crypto::{create_vault_check_header, derive_root_key};
        let dir = tempfile::TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let first = KeyProfile::new(vault_id.0, 1).unwrap();
        let second = KeyProfile::new(vault_id.0, 2).unwrap();
        let root1 = derive_root_key("correct horse battery staple", &first).unwrap();
        let root2 = derive_root_key("correct horse battery staple", &second).unwrap();
        let header1 = create_vault_check_header(&root1, first.clone()).unwrap();
        let header2 = create_vault_check_header(&root2, second.clone()).unwrap();
        let key1 = derive_purpose_key(&root1, &first, KeyPurpose::Event).unwrap();
        let key2 = derive_purpose_key(&root2, &second, KeyPurpose::Event).unwrap();
        let config = ClientConfig {
            database_path: dir.path().join("epochs.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config.clone(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
        client
            .unlock(&first, &header1, "correct horse battery staple")
            .unwrap();
        client
            .unlock(&second, &header2, "correct horse battery staple")
            .unwrap();
        drop(client);
        let client = Client::open(config, DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
        client
            .unlock(&first, &header1, "correct horse battery staple")
            .unwrap();
        for (cursor, profile, key) in [(1, &second, &key2), (2, &first, &key1)] {
            let mut event = Envelope {
                owner_only: false,
                protocol_version: PROTOCOL_VERSION,
                envelope_id: EnvelopeId::new(),
                command_id: None,
                vault_id,
                producer_device_id: DeviceId::new(),
                producer_sequence: SourceSequence(1),
                key_epoch: profile.key_epoch,
                crypto_suite: profile.crypto_suite,
                profile_fingerprint: profile.fingerprint().unwrap(),
                purpose: EnvelopePurpose::Event,
                route: None,
                compaction: None,
                origin_tag: None,
                ciphertext: Vec::new(),
            };
            event.origin_tag = Some(peppy_protocol::publisher_pin_origin_tag(event.envelope_id));
            let plain = br#"{"kind":"publisher_pin","version":1,"plugin_id":"com.example.plugin","parent":null,"resolves":[],"decision":{"action":"revoke"}}"#;
            event.ciphertext =
                seal_frame(&encrypt(key, &event.aad_bytes().unwrap(), plain).unwrap());
            client.ingest(&event, Cursor(cursor)).unwrap();
        }
        let first_pass = client.apply_pending(10).unwrap();
        assert_eq!((first_pass.applied, first_pass.waiting_for_keys), (1, 1));
        client
            .unlock(&second, &header2, "correct horse battery staple")
            .unwrap();
        assert_eq!(client.apply_pending(10).unwrap().applied, 1);
        let store = client.lock().unwrap();
        let rows: Vec<i64> = store
            .conn
            .prepare("SELECT cursor FROM publisher_pin_observations ORDER BY cursor")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![1, 2]);
    }
}
