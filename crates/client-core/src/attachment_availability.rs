use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentAvailability {
    Ready,
    Downloading,
    NotDownloaded,
    Evicted,
    HeldOnPhone,
    PhoneUploadPending,
    Removed,
    CleanupPending,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachmentAvailabilityInfo {
    pub availability: AttachmentAvailability,
    pub preview_attachment_id: Option<AttachmentId>,
}

impl Client {
    /// Returns index-aligned availability under one lock, for at most 100 attachments.
    pub fn attachment_availability(
        &self,
        ids: &[AttachmentId],
    ) -> Result<Vec<AttachmentAvailabilityInfo>, Error> {
        self.attachment_availability_at(ids, notifications::now_ms())
    }

    fn attachment_availability_at(
        &self,
        ids: &[AttachmentId],
        now: i64,
    ) -> Result<Vec<AttachmentAvailabilityInfo>, Error> {
        if ids.len() > 100 {
            return Err(Error::InvalidRequest("too many attachments"));
        }
        let store = self.lock()?;
        ids.iter()
            .map(|id| availability_in(&store.conn, *id, now))
            .collect()
    }
}

fn availability_in(
    conn: &Connection,
    id: AttachmentId,
    now: i64,
) -> Result<AttachmentAvailabilityInfo, Error> {
    use AttachmentAvailability as A;
    let Some(row) = attachment_row(conn, id)? else {
        return Ok(AttachmentAvailabilityInfo {
            availability: A::Unavailable,
            preview_attachment_id: None,
        });
    };
    let availability = if attachment_retention::is_removed(conn, id)? {
        A::Removed
    } else if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM attachment_cleanup_intents WHERE attachment_id=?)",
        [id.to_string()],
        |r| r.get::<_, bool>(0),
    )? {
        A::CleanupPending
    } else if media_cache::gateway_mms_ciphertext_evicted(conn, id)? {
        if row.remote_object_id.is_some() {
            A::Evicted
        } else {
            A::Unavailable
        }
    } else if row.state.is_local() {
        A::Ready
    } else {
        match deferred_media::deferred_status_in(conn, id, now)? {
            Some(DeferredMediaStatus::Held) => A::HeldOnPhone,
            Some(DeferredMediaStatus::UploadQueued | DeferredMediaStatus::Retryable { .. }) => {
                A::PhoneUploadPending
            }
            _ if row.remote_object_id.is_none() => A::Unavailable,
            _ if conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM attachment_demand WHERE attachment_id=?)",
                [id.to_string()],
                |r| r.get::<_, bool>(0),
            )? =>
            {
                A::Downloading
            }
            _ => A::NotDownloaded,
        }
    };
    let preview_attachment_id = if matches!(availability, A::HeldOnPhone | A::PhoneUploadPending) {
        local_preview(conn, id)?
    } else {
        None
    };
    Ok(AttachmentAvailabilityInfo {
        availability,
        preview_attachment_id,
    })
}

/// The local preview of a held original, located by the original's own message so the lookup
/// uses the primary key. The preview must itself be ready under the same rules as any attachment.
fn local_preview(conn: &Connection, id: AttachmentId) -> Result<Option<AttachmentId>, Error> {
    let preview: Option<String> = conn
        .query_row(
            "SELECT m.thumbnail_attachment_id FROM mms_deferred_originals d JOIN message_media_meta m ON m.message_id=d.message_id AND m.attachment_id=d.attachment_id WHERE d.attachment_id=? AND m.thumbnail_attachment_id IS NOT NULL",
            [id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(preview) = preview else {
        return Ok(None);
    };
    let preview = parse(&preview)?;
    let ready = attachment_row(conn, preview)?.is_some_and(|row| row.state.is_local())
        && !attachment_retention::is_removed(conn, preview)?
        && !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachment_cleanup_intents WHERE attachment_id=?)",
            [preview.to_string()],
            |r| r.get::<_, bool>(0),
        )?
        && !media_cache::gateway_mms_ciphertext_evicted(conn, preview)?;
    Ok(ready.then_some(preview))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(dir: &tempfile::TempDir) -> Client {
        Client::open(
            ClientConfig {
                database_path: dir.path().join("test.db"),
                vault_id: VaultId::new(),
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap()
    }

    fn insert(conn: &Connection, state: &str, remote: Option<&str>) -> AttachmentId {
        let id = AttachmentId::new();
        conn.execute(
            "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key,remote_object_id) VALUES(?,?, 'image/png','test',1,1,'hash',1,?,?)",
            params![id.to_string(), state, vec![0_u8; 32], remote],
        ).unwrap();
        id
    }

    #[test]
    fn empty_missing_and_batch_limit() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = client(&dir);
        let id = AttachmentId::new();
        assert!(client.attachment_availability(&[]).unwrap().is_empty());
        assert_eq!(
            client.attachment_availability(&[id]).unwrap()[0].availability,
            AttachmentAvailability::Unavailable
        );
        assert!(matches!(
            client.attachment_availability(&[id; 101]),
            Err(Error::InvalidRequest(_))
        ));
    }

    #[test]
    fn states_precedence_preview_and_alignment() {
        use AttachmentAvailability as A;
        let dir = tempfile::TempDir::new().unwrap();
        let client = client(&dir);
        let store = client.lock().unwrap();
        let conn = &store.conn;
        let ready = insert(conn, "available", None);
        let remote = insert(conn, "pending_download", Some("remote"));
        let downloading = insert(conn, "pending_download", Some("remote"));
        conn.execute(
            "INSERT INTO attachment_demand VALUES(?,0)",
            [downloading.to_string()],
        )
        .unwrap();
        let evicted = insert(conn, "uploaded", Some("remote"));
        let evicted_without_remote = insert(conn, "uploaded", None);
        for id in [evicted, evicted_without_remote] {
            conn.execute(
                "INSERT INTO gateway_mms_media_evictions(attachment_id,marked_at) VALUES(?,0)",
                [id.to_string()],
            )
            .unwrap();
        }
        let removed = insert(conn, "available", None);
        conn.execute(
            "INSERT INTO attachment_remote_state VALUES(?,1)",
            [removed.to_string()],
        )
        .unwrap();
        let cleanup = insert(conn, "available", None);
        conn.execute(
            "INSERT INTO attachment_cleanup_intents VALUES(?)",
            [cleanup.to_string()],
        )
        .unwrap();
        let held = insert(conn, "pending_download", None);
        let queued = insert(conn, "pending_download", None);
        let held_message = MessageId::new();
        for (id, message, requested) in [(held, held_message, 0), (queued, MessageId::new(), 1)] {
            conn.execute(
                "INSERT INTO mms_deferred_originals(attachment_id,message_id,source_device_id,descriptor,requested) VALUES(?,?,?,X'00',?)",
                params![id.to_string(), message.to_string(), DeviceId::new().to_string(), requested],
            ).unwrap();
        }
        conn.execute("INSERT INTO message_media_meta(message_id,attachment_id,thumbnail_attachment_id) VALUES(?,?,?)", params![held_message.to_string(), held.to_string(), ready.to_string()]).unwrap();
        // A preview of another message must not be chosen for this original.
        conn.execute("INSERT INTO message_media_meta(message_id,attachment_id,thumbnail_attachment_id) VALUES(?,?,?)", params![MessageId::new().to_string(), queued.to_string(), ready.to_string()]).unwrap();
        drop(store);
        let ids = [
            ready,
            remote,
            downloading,
            evicted,
            evicted_without_remote,
            removed,
            cleanup,
            held,
            queued,
            AttachmentId::new(),
            ready,
        ];
        let result = client.attachment_availability_at(&ids, 1).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|info| info.availability)
                .collect::<Vec<_>>(),
            vec![
                A::Ready,
                A::NotDownloaded,
                A::Downloading,
                A::Evicted,
                A::Unavailable,
                A::Removed,
                A::CleanupPending,
                A::HeldOnPhone,
                A::PhoneUploadPending,
                A::Unavailable,
                A::Ready
            ]
        );
        assert_eq!(result[7].preview_attachment_id, Some(ready));
        assert_eq!(result[8].preview_attachment_id, None);
        let store = client.lock().unwrap();
        store
            .conn
            .execute(
                "INSERT INTO attachment_remote_state VALUES(?,1)",
                [ready.to_string()],
            )
            .unwrap();
        drop(store);
        assert_eq!(
            client.attachment_availability_at(&[held], 1).unwrap()[0].preview_attachment_id,
            None
        );
        let store = client.lock().unwrap();
        store
            .conn
            .execute("DELETE FROM attachment_remote_state", [])
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE attachments SET state='pending_download' WHERE attachment_id=?",
                [ready.to_string()],
            )
            .unwrap();
        drop(store);
        assert_eq!(
            client.attachment_availability_at(&[held], 400_000).unwrap()[0].preview_attachment_id,
            None
        );
        assert_eq!(
            client
                .attachment_availability_at(&[queued], 400_000)
                .unwrap()[0]
                .availability,
            A::PhoneUploadPending
        );
    }
}
