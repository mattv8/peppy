use crate::networks::payload::{
    NetworkAccountState, NetworkAccountStatus, NetworkAttachment, NetworkAttachmentState,
    NetworkConnectorRegistered, NetworkConversation, NetworkDirection, NetworkMessage,
    NetworkMessageUpdate, NetworkPlaceholder, NetworkReactions, network_message_id,
};
use crate::{
    Client, ConversationFolder, Ctx, Cursor, DeviceId, Envelope, EnvelopeId, EnvelopePurpose,
    Error, IngestResult, PROTOCOL_VERSION, PrivatePayload, RcsProviderRow, RcsProviderRowRoute,
    SourceSequence, Store,
};
#[cfg(test)]
use crate::{Opened, open_payload};
use peppy_domain::ConversationId;
use std::sync::MutexGuard;
use uuid::Uuid;

/// A linked gateway and its two-member conversation, for cross-client tests.
pub struct LinkedReplyFixture {
    pub gateway: Client,
    pub conversation_id: ConversationId,
}

impl LinkedReplyFixture {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        peer: &Client,
        profile: &peppy_crypto::KeyProfile,
        header: &peppy_crypto::VaultCheckHeader,
        passphrase: &str,
        database_key: crate::DatabaseKey,
        database_path: std::path::PathBuf,
        gateway_device_id: DeviceId,
        own_number: Option<&str>,
    ) -> Result<Self, Error> {
        let gateway = Client::open(
            crate::ClientConfig {
                database_path,
                vault_id: peppy_domain::VaultId(profile.vault_id),
                device_id: gateway_device_id,
            },
            database_key,
        )?;
        gateway.set_server_compaction_state(true, true)?;
        gateway.unlock(profile, header, passphrase)?;
        let now = crate::notifications::now_ms();
        gateway.publish_rcs_capability(
            &crate::RcsLinkStatusEvent {
                gateway_device_id,
                state: crate::RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[],
            now,
        )?;
        gateway.record_rcs_link_lifecycle(
            crate::RcsCapabilityState::Linked,
            true,
            true,
            true,
            now,
            now,
        )?;
        gateway.lock()?.conn.execute(
            "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            [serde_json::json!({"link_generation": 1, "session_generation": 1, "context_revision": 1, "link_state": 0}).to_string()],
        )?;
        if let Some(number) = own_number {
            gateway.set_mms_own_address("sim-1", number)?;
        }
        let participants = ["+14155550100", "+14155552671", "+14155552672"]
            .into_iter()
            .enumerate()
            .map(|(index, number)| {
                serde_json::json!({
                    "participant_id": format!("p-{number}"), "identifier_type": 1,
                    "raw_number": number, "formatted_number": number,
                    "participant_id_present": true, "number_present": true, "visible": true,
                    "self": index == 0, "canonical_address": number,
                    "canonical_address_present": true, "display_name": "",
                })
            })
            .collect::<Vec<_>>();
        let snapshot = serde_json::json!({
            "code": "conversation_candidate_snapshot", "snapshot_token": "1:2:1",
            "generation": 1, "stream_epoch": 2, "revision": 1, "run_incarnation": "run",
            "pairing_evidence_id": "pairing", "complete": true,
            "conversations": [{
                "google_conversation_id": "g-weekend", "conversation_type": 2,
                "conversation_status": 1, "classification": "eligible", "group": true,
                "visible_non_self_count": 2, "last_message_ms": now, "participants": participants,
                "name": "Weekend", "is_group_chat": true, "read_only": false,
                "invisible_participant_count": 0, "member_digest": "digest-2",
            }],
        });
        gateway.ingest_group_candidates(&snapshot.to_string(), now)?;
        let context = gateway
            .rcs_receive_context("g-weekend")?
            .ok_or(Error::NotFound)?;
        gateway.ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            crate::RcsProjectedRecord {
                google_message_id: "link-message".into(),
                google_conversation_id: "g-weekend".into(),
                direction: crate::Direction::Incoming,
                body: "link history".into(),
                sent_at_ms: Some(now),
                tmp_id: None,
                rcs_reported: true,
                e2ee_reported: None,
                alternate_message_ids: Vec::new(),
                attachments: Vec::new(),
            },
            Some(crate::RcsGroupSender::Address("+14155552671".into())),
            crate::RcsObservationProvenance::Live,
        )?;
        replay_linked_reply(&gateway, peer)?;
        Ok(Self {
            gateway,
            conversation_id: context.conversation_id,
        })
    }

    pub fn replay_peer(&self, peer: &Client) -> Result<(), Error> {
        replay_linked_reply(peer, &self.gateway)
    }

    pub fn pending_commands(&self) -> Result<Vec<crate::PendingAutomaticCommand>, Error> {
        self.gateway.pending_automatic_commands()
    }

    pub fn stored_group_fields(
        &self,
        command: crate::CommandId,
    ) -> Result<(Option<u64>, bool), Error> {
        let fields = crate::rcs_group::send_fields(&self.gateway.lock()?.conn, command)?;
        Ok((
            fields.expected_member_revision,
            fields.group_create.is_some(),
        ))
    }
}

fn replay_linked_reply(sender: &Client, receiver: &Client) -> Result<(), Error> {
    let mut cursor = receiver.receive_cursor()?.0;
    for envelope in sender.pending_outbox()? {
        cursor += 1;
        receiver.ingest(&envelope, Cursor(cursor))?;
    }
    receiver.observe_replay_head(Cursor(cursor))?;
    receiver.apply_pending(100)?;
    Ok(())
}

#[doc(hidden)]
pub struct StoreLockForTest<'a>(MutexGuard<'a, Store>);

impl Drop for StoreLockForTest<'_> {
    fn drop(&mut self) {
        let _ = &self.0;
    }
}

impl Client {
    /// Test-only inspection of network media references and prepared slots.
    #[doc(hidden)]
    pub fn network_attachment_exists(
        &self,
        attachment_id: peppy_domain::AttachmentId,
    ) -> Result<bool, Error> {
        let guard = self.lock()?;
        guard.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM network_attachment_refs WHERE attachment_id=?1 UNION ALL SELECT 1 FROM network_media_local WHERE prepared_attachment_id=?1)",
            [attachment_id.to_string()],
            |row| row.get(0),
        ).map_err(Into::into)
    }

    #[doc(hidden)]
    pub fn route_rcs_provider_row_at(
        &self,
        row: RcsProviderRow,
        now_ms: i64,
    ) -> Result<RcsProviderRowRoute, Error> {
        self.route_rcs_provider_row_result_at(row, move || now_ms)
            .map(|result| result.route)
    }

    #[doc(hidden)]
    pub fn hold_store_lock_for_test(&self) -> Result<StoreLockForTest<'_>, Error> {
        self.lock().map(StoreLockForTest)
    }

    /// Queued outbox envelopes that are not this device's `network_records_capability` record
    /// (published once per device and epoch at unlock, ADR A4). Tests that count the user's own
    /// records use this so the capability record does not change their expectations.
    #[cfg(test)]
    pub(crate) fn pending_outbox_without_capability(&self) -> Result<Vec<Envelope>, Error> {
        let envelopes = self.pending_outbox()?;
        let mut guard = self.lock()?;
        let (_, ctx) = guard.parts();
        Ok(envelopes
            .into_iter()
            .filter(|envelope| !is_capability_envelope(&ctx, envelope))
            .collect())
    }
}

#[cfg(test)]
fn is_capability_payload(payload: &PrivatePayload) -> bool {
    matches!(payload, PrivatePayload::NetworkRecordsCapability(_))
}

#[cfg(test)]
pub(crate) fn is_capability_envelope(ctx: &Ctx, envelope: &Envelope) -> bool {
    matches!(
        open_payload(ctx, envelope),
        Ok(Opened::Payload(payload)) if is_capability_payload(&payload)
    )
}

/// Journals network records into `client` for tests, through the normal ingest and apply path.
/// The registration is produced by a fake peer device; every other record is produced by the
/// connector device. Each record takes the next journal cursor, so a record is authorized by the
/// registration that precedes it in the journal (C1). Nothing here touches the outbox.
pub struct NetworkSeed<'a> {
    client: &'a Client,
    connector: DeviceId,
    sequence: u64,
}

impl<'a> NetworkSeed<'a> {
    /// A seed whose records come from `device` without any registration in the journal. Its
    /// records are quarantined until a registration of `device` precedes them.
    pub fn as_device(client: &'a Client, device: DeviceId) -> Self {
        Self {
            client,
            connector: device,
            sequence: 0,
        }
    }

    /// Journals a registration of `connector_device` for `networks` from a fake peer device.
    pub fn register(
        client: &'a Client,
        connector_device: DeviceId,
        networks: Vec<String>,
    ) -> Result<Self, Error> {
        let mut seed = Self::as_device(client, connector_device);
        let registration = PrivatePayload::NetworkConnectorRegistered(NetworkConnectorRegistered {
            connector_device_id: connector_device,
            networks,
            revoked: false,
            at_ms: crate::notifications::now_ms(),
        });
        seed.journal(DeviceId::new(), &registration)?;
        Ok(seed)
    }

    /// Journals a conversation record produced by the connector.
    pub fn conversation(&mut self, conversation: NetworkConversation) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::NetworkConversation(conversation))
    }

    /// Journals a message record (incoming or outgoing) produced by the connector.
    pub fn message(&mut self, message: NetworkMessage) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::NetworkMessage(message))
    }

    /// Journals a network message update produced by the connector.
    pub fn message_update(&mut self, update: NetworkMessageUpdate) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::NetworkMessageUpdate(update))
    }

    /// Journals an account state of `network`/`account_id` produced by the connector, observed now.
    pub fn account_state(
        &mut self,
        network: &str,
        account_id: &str,
        state: NetworkAccountStatus,
        display_name: &str,
    ) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::NetworkAccountState(NetworkAccountState {
            network: network.to_owned(),
            account_id: account_id.to_owned(),
            display_name: display_name.to_owned(),
            state,
            observed_at_ms: crate::notifications::now_ms(),
        }))
    }

    /// Seeds an incoming message with one attachment (slot 0) that is available and openable on
    /// this device. The bytes go through the production media path: `prepare_attachment_from_bytes`
    /// encrypts them into the local store, `mark_attachment_uploaded` records the upload, and
    /// `descriptor_for_attachment` builds the descriptor a connector would publish. The message
    /// then arrives through the normal journal and apply path. A real reader would download the
    /// ciphertext; this device already holds it, so no download happens.
    pub fn available_attachment(
        &mut self,
        conversation: &NetworkConversation,
        message_remote_id: &str,
        media_type: &str,
        bytes: &[u8],
    ) -> Result<peppy_domain::AttachmentId, Error> {
        let info = self
            .client
            .prepare_attachment_from_bytes(bytes, media_type, "attachment")?;
        self.client
            .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())?;
        let descriptor = {
            let guard = self.client.lock()?;
            crate::descriptor_for_attachment(&guard.conn, info.attachment_id)?
                .ok_or(Error::Database)?
        };
        let message = NetworkMessage {
            message_id: network_message_id(
                &conversation.network,
                &conversation.account_id,
                &conversation.remote_ref,
                message_remote_id,
            ),
            conversation_id: conversation.conversation_id,
            conversation_ref: conversation.remote_ref.clone(),
            network: conversation.network.clone(),
            account_id: conversation.account_id.clone(),
            remote_id: message_remote_id.to_owned(),
            request_id: None,
            direction: NetworkDirection::Incoming,
            sender_ref: "sender".into(),
            sender_name: None,
            body: String::new(),
            reply_to_remote_id: None,
            sent_at_ms: crate::notifications::now_ms(),
            attachments: vec![NetworkAttachment {
                slot: 0,
                attachment: Some(descriptor),
                media_type: media_type.to_owned(),
                name: "attachment".into(),
                byte_size: bytes.len() as u64,
                state: NetworkAttachmentState::Available,
            }],
            placeholder: NetworkPlaceholder::None,
            imported: false,
        };
        self.message(message)?;
        Ok(info.attachment_id)
    }

    /// Exercises the receiving replica's verified-download installation path.
    pub fn downloaded_attachment(
        &mut self,
        conversation: &NetworkConversation,
        message_remote_id: &str,
        media_type: &str,
        bytes: &[u8],
    ) -> Result<peppy_domain::AttachmentId, Error> {
        let id = self.available_attachment(conversation, message_remote_id, media_type, bytes)?;
        let download = {
            let guard = self.client.lock()?;
            let download = guard.media_dir.join("tmp").join(Uuid::new_v4().to_string());
            std::fs::copy(crate::media::cipher_path(&guard.media_dir, id), &download)
                .map_err(|_| Error::Storage)?;
            guard.conn.execute(
                "UPDATE attachments SET state='pending_download' WHERE attachment_id=?",
                [id.to_string()],
            )?;
            download
        };
        let result = self.client.install_downloaded_attachment(id, &download);
        let _ = std::fs::remove_file(download);
        result?;
        Ok(id)
    }

    /// Journals a reaction set for a message produced by the connector.
    pub fn reactions(&mut self, reactions: NetworkReactions) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::NetworkReactions(reactions))
    }

    /// Journals a pin event for any conversation id, produced by the connector.
    pub fn pin(
        &mut self,
        conversation_id: ConversationId,
        pinned: bool,
        logical_revision: u64,
    ) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::ConversationPin {
            conversation_id,
            pinned,
            logical_revision,
            writer_device_id: self.connector.to_string(),
        })
    }

    /// Journals a folder event for any conversation id, produced by the connector.
    pub fn folder(
        &mut self,
        conversation_id: ConversationId,
        folder: ConversationFolder,
        logical_revision: u64,
    ) -> Result<(), Error> {
        self.journal_as_connector(&PrivatePayload::ConversationFolder {
            conversation_id,
            folder,
            archived_through_ms: None,
            logical_revision,
            writer_device_id: self.connector.to_string(),
        })
    }

    fn journal_as_connector(&mut self, payload: &PrivatePayload) -> Result<(), Error> {
        self.journal(self.connector, payload)
    }

    fn journal(&mut self, producer: DeviceId, payload: &PrivatePayload) -> Result<(), Error> {
        self.sequence += 1;
        let envelope = {
            let mut guard = self.client.lock()?;
            let (_, ctx) = guard.parts();
            seal_as(&ctx, producer, self.sequence, payload)?
        };
        let cursor = self.client.receive_cursor()?.0 + 1;
        if !matches!(
            self.client.ingest(&envelope, Cursor(cursor))?,
            IngestResult::Journaled
        ) {
            return Err(Error::InvalidRequest("network seed"));
        }
        self.client.observe_replay_head(Cursor(cursor))?;
        let report = self.client.apply_pending(100)?;
        if report.applied != 1 || report.quarantined != 0 {
            return Err(Error::InvalidRequest("network seed"));
        }
        Ok(())
    }
}

/// Seals `payload` as an event envelope from `producer`, with the client's active epoch keys.
fn seal_as(
    ctx: &Ctx,
    producer: DeviceId,
    sequence: u64,
    payload: &PrivatePayload,
) -> Result<Envelope, Error> {
    let epoch = ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
    let keys = ctx.keys.get(&epoch).ok_or(Error::KeysUnavailable)?;
    let mut envelope = Envelope {
        protocol_version: PROTOCOL_VERSION,
        envelope_id: EnvelopeId::new(),
        command_id: None,
        vault_id: ctx.vault_id,
        producer_device_id: producer,
        producer_sequence: SourceSequence(sequence),
        key_epoch: epoch,
        crypto_suite: keys.profile.crypto_suite,
        profile_fingerprint: keys.fingerprint.clone(),
        purpose: EnvelopePurpose::Event,
        route: None,
        owner_only: matches!(payload, PrivatePayload::NetworkConnectorRegistered(_)),
        compaction: None,
        origin_tag: None,
        ciphertext: Vec::new(),
    };
    let plain = crate::serialize_authenticated_payload(payload, None)?;
    let aad = envelope.aad_bytes().map_err(|_| Error::Database)?;
    let sealed = peppy_crypto::encrypt(&keys.event, &aad, &plain).map_err(|_| Error::Crypto)?;
    envelope.ciphertext = crate::seal_frame(&sealed);
    envelope.validate().map_err(|_| Error::Database)?;
    Ok(envelope)
}
