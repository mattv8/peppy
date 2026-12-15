use super::*;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize)]
pub struct McpCommand {
    pub grant_id: Uuid,
    pub tool: String,
    pub idempotency_key: String,
    pub conversation_id: ConversationId,
    pub recipients: Vec<String>,
    pub body: String,
    pub attachment_ids: Vec<AttachmentId>,
    pub route: GatewayRoute,
    pub expected_transport: Transport,
    /// SHA-256 of the canonical caller request, before generated IDs, route lookup, or preflight.
    pub request_hash: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpQueuedCommand {
    pub message_id: MessageId,
    pub command_id: CommandId,
    pub envelope_id: EnvelopeId,
    pub conversation_id: ConversationId,
    pub attachment_ids: Vec<AttachmentId>,
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS mcp_command_receipts(grant_id TEXT NOT NULL,tool TEXT NOT NULL,idempotency_key TEXT NOT NULL,input_hash BLOB NOT NULL,response TEXT NOT NULL,PRIMARY KEY(grant_id,tool,idempotency_key));")?;
    Ok(())
}
impl Client {
    pub fn lookup_mcp_command(
        &self,
        grant_id: Uuid,
        tool: &str,
        idempotency_key: &str,
        request_hash: &[u8],
    ) -> Result<Option<McpQueuedCommand>, Error> {
        let store = self.lock()?;
        let prior: Option<(Vec<u8>, String)> = store.conn.query_row("SELECT input_hash,response FROM mcp_command_receipts WHERE grant_id=? AND tool=? AND idempotency_key=?", params![grant_id.to_string(), tool, idempotency_key], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        match prior {
            None => Ok(None),
            Some((stored, response)) if stored == request_hash => serde_json::from_str(&response)
                .map(Some)
                .map_err(|_| Error::Database),
            Some(_) => Err(Error::Conflict),
        }
    }
    pub fn queue_mcp_command(&self, command: McpCommand) -> Result<McpQueuedCommand, Error> {
        if command.tool.is_empty()
            || command.tool.len() > 64
            || command.idempotency_key.is_empty()
            || command.idempotency_key.len() > 256
        {
            return Err(Error::InvalidRequest("idempotency key"));
        }
        if command.request_hash.len() != 32 {
            return Err(Error::InvalidRequest("idempotency hash"));
        }
        let hash = command.request_hash.clone();
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<(Vec<u8>, String)> = tx.query_row("SELECT input_hash,response FROM mcp_command_receipts WHERE grant_id=? AND tool=? AND idempotency_key=?", params![command.grant_id.to_string(), command.tool, command.idempotency_key], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        if let Some((old_hash, response)) = prior {
            if old_hash != hash {
                return Err(Error::Conflict);
            }
            return serde_json::from_str(&response).map_err(|_| Error::Database);
        }
        let transport = compose_transport(
            &command.recipients,
            &command.body,
            !command.attachment_ids.is_empty(),
        );
        if transport != command.expected_transport {
            return Err(Error::InvalidRequest("transport changed; retry"));
        }
        let is_group = rcs_group::is_group_conversation(&tx, command.conversation_id)?
            || rcs_group::group_is_withdrawn(&tx, command.conversation_id)?
            || rcs_group::is_legacy_carrier_group_conversation(&tx, command.conversation_id)?;
        let target_conversation_id = if command.recipients.len() == 1 && !is_group {
            crate::conversation_match::resolve_send_conversation_for_route(
                &tx,
                ctx.device_id,
                command.conversation_id,
                &command.recipients,
                &command.route,
            )?
        } else {
            crate::conversation_merge::survivor(&tx, command.conversation_id)?
        };
        rcs_group::ensure_not_underpopulated_group_send(
            &tx,
            target_conversation_id,
            &command.recipients,
        )?;
        if transport == Transport::Sms {
            validate_outgoing(
                &OutgoingSms {
                    conversation_id: target_conversation_id,
                    recipients: command.recipients.clone(),
                    body: command.body.clone(),
                },
                &command.route,
            )?;
        } else {
            validate_outgoing_mms(
                &command.recipients,
                &command.body,
                &command.attachment_ids,
                None,
                &command.route,
            )?;
        }
        if command.recipients.len() > 1
            && (rcs_mapping::merge_pending(&tx, command.conversation_id)?
                || (target_conversation_id != command.conversation_id
                    && rcs_mapping::merge_pending(&tx, target_conversation_id)?))
        {
            return Err(Error::InvalidRequest("conversation is not a group"));
        }
        let rostered = rcs_group::is_group_conversation(&tx, target_conversation_id)?;
        let legacy_members = rcs_group::legacy_carrier_group_members(&tx, target_conversation_id)?;
        if command.recipients.len() > 1 && !rostered {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_mirror_ids WHERE conversation_id=?1) OR EXISTS(SELECT 1 FROM addresses WHERE conversation_id=?1) OR EXISTS(SELECT 1 FROM messages WHERE conversation_id=?1 OR effective_conversation_id=?1)",
                [target_conversation_id.to_string()], |row| row.get(0),
            )?;
            if (exists || rcs_mapping::has_link_authority(&tx, target_conversation_id)?)
                && legacy_members.is_none()
            {
                return Err(Error::InvalidRequest("conversation is not a group"));
            }
        }
        let group = if command.recipients.len() > 1 || is_group {
            let gateway = match &command.route {
                GatewayRoute::Carrier {
                    gateway_device_id, ..
                }
                | GatewayRoute::RcsLink { gateway_device_id } => *gateway_device_id,
            };
            let revision = crate::group_metadata::member_revision(&tx, target_conversation_id)?;
            if let Some(check) = rcs_group::check_linked_group_send(
                &tx,
                target_conversation_id,
                &command.recipients,
                false,
                revision,
                gateway,
            )? {
                match check.refusal {
                    Some(LinkedGroupRefusal::Withdrawn) => {
                        return Err(Error::InvalidRequest("group withdrawn"));
                    }
                    Some(LinkedGroupRefusal::NotLinkOwner) => {
                        return Err(Error::InvalidRequest("group route"));
                    }
                    Some(LinkedGroupRefusal::MembersChanged) => {
                        return Err(Error::GroupMembersChanged);
                    }
                    None => {}
                }
            }
            if command.recipients.len() > 1 {
                match rcs_group::group_send_members(&tx, &command.recipients) {
                    Ok(members) => {
                        if legacy_members
                            .as_ref()
                            .is_some_and(|legacy| legacy != &members || members.len() < 2)
                        {
                            return Err(Error::GroupMembersChanged);
                        }
                        rcs_group::prepare_quick_reply_group_send_with_members(
                            &tx,
                            &ctx,
                            target_conversation_id,
                            &members,
                            revision,
                            notifications::now_ms(),
                        )?
                    }
                    Err(Error::InvalidRequest("group recipients must be canonical"))
                        if !is_group =>
                    {
                        None
                    }
                    Err(error) => return Err(error),
                }
            } else {
                None
            }
        } else {
            None
        };
        let result = queue_message(
            &tx,
            &ctx,
            OutgoingSms {
                conversation_id: target_conversation_id,
                recipients: command.recipients,
                body: command.body,
            },
            &command.route,
            local_references(&tx, &command.attachment_ids)?,
            transport,
            None,
            None,
            group,
            None,
        )?;
        let response = McpQueuedCommand {
            message_id: result.message_id,
            command_id: result.command_id,
            envelope_id: result.envelope_id,
            conversation_id: result.conversation_id,
            attachment_ids: command.attachment_ids.clone(),
        };
        tx.execute("INSERT INTO mcp_command_receipts(grant_id,tool,idempotency_key,input_hash,response) VALUES(?,?,?,?,?)", params![command.grant_id.to_string(), command.tool, command.idempotency_key, hash, serde_json::to_string(&response).map_err(|_| Error::Database)?])?;
        tx.commit()?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_crypto::create_vault_check_header;

    fn opened(path: std::path::PathBuf, vault: VaultId, device: DeviceId) -> Client {
        let client = Client::open(
            ClientConfig {
                database_path: path,
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let root = derive_root_key("mcp commands test phrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        client
            .unlock(&profile, &header, "mcp commands test phrase")
            .unwrap();
        client
    }
    fn command(
        grant: Uuid,
        key: &str,
        body: &str,
        route: GatewayRoute,
        conversation_id: ConversationId,
    ) -> McpCommand {
        McpCommand {
            grant_id: grant,
            tool: "send_message".into(),
            idempotency_key: key.into(),
            conversation_id,
            recipients: vec!["15551234567".into()],
            body: body.into(),
            attachment_ids: Vec::new(),
            route,
            expected_transport: Transport::Sms,
            request_hash: Sha256::digest([key.as_bytes(), body.as_bytes()].concat()).to_vec(),
        }
    }
    fn route() -> GatewayRoute {
        GatewayRoute::Carrier {
            gateway_device_id: DeviceId::new(),
            subscription_id: "sim-1".into(),
        }
    }

    fn pending_remote_attachment(
        client: &Client,
        directory: &std::path::Path,
    ) -> (AttachmentId, std::path::PathBuf, std::path::PathBuf) {
        let source = directory.join("image.bin");
        std::fs::write(&source, b"prepared image").unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "image.png")
            .unwrap();
        let (cipher_path, downloaded) = {
            let store = client.lock().unwrap();
            let cipher_path = crate::media::cipher_path(&store.media_dir, attachment.attachment_id);
            let downloaded = directory.join("downloaded.ciphertext");
            std::fs::copy(&cipher_path, &downloaded).unwrap();
            (cipher_path, downloaded)
        };
        client
            .mark_attachment_uploaded(attachment.attachment_id, &Uuid::new_v4().to_string())
            .unwrap();
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE attachments SET state=? WHERE attachment_id=?",
                params![
                    AttachmentState::PendingDownload.code(),
                    attachment.attachment_id.to_string()
                ],
            )
            .unwrap();
        (attachment.attachment_id, cipher_path, downloaded)
    }

    #[test]
    fn retry_replays_one_command_and_conflicting_input_is_rejected_without_mutation() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let grant = Uuid::new_v4();
        let route = route();
        let conversation = ConversationId::new();
        let first = client
            .queue_mcp_command(command(grant, "key", "first", route.clone(), conversation))
            .unwrap();
        let replay = client
            .queue_mcp_command(command(grant, "key", "first", route.clone(), conversation))
            .unwrap();
        assert_eq!(first, replay);
        assert_eq!(client.pending_outbox_without_capability().unwrap().len(), 1);
        assert_eq!(
            client
                .queue_mcp_command(command(grant, "key", "different", route, conversation))
                .unwrap_err(),
            Error::Conflict
        );
        assert_eq!(client.pending_outbox_without_capability().unwrap().len(), 1);
    }

    #[test]
    fn same_key_is_isolated_by_grant_and_survives_cache_only_reopen() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("mcp.db");
        let vault = VaultId::new();
        let device = DeviceId::new();
        let client = opened(path.clone(), vault, device);
        let grant = Uuid::new_v4();
        let route = route();
        let conversation = ConversationId::new();
        let first = client
            .queue_mcp_command(command(grant, "key", "body", route.clone(), conversation))
            .unwrap();
        let second = client
            .queue_mcp_command(command(
                Uuid::new_v4(),
                "key",
                "body",
                route.clone(),
                conversation,
            ))
            .unwrap();
        assert_ne!(first.command_id, second.command_id);
        let cache = client.export_native_key_cache(1).unwrap();
        drop(client);
        let reopened = Client::open(
            ClientConfig {
                database_path: path,
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        reopened.import_native_key_cache(&cache).unwrap();
        assert_eq!(
            reopened
                .queue_mcp_command(command(grant, "key", "body", route, conversation))
                .unwrap(),
            first
        );
        assert_eq!(
            reopened.pending_outbox_without_capability().unwrap().len(),
            2
        );
    }

    #[test]
    fn group_text_queues_once_as_mms_and_replays() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let grant = Uuid::new_v4();
        let mut command = command(grant, "group", "hello", route(), ConversationId::new());
        command.recipients.push("15557654321".into());
        command.expected_transport = Transport::Mms;

        assert_eq!(
            client.mcp_send_transport(&command.recipients, &command.body, &command.attachment_ids),
            Transport::Mms
        );
        let first = client.queue_mcp_command(command.clone()).unwrap();
        assert_eq!(client.queue_mcp_command(command).unwrap(), first);
        assert_eq!(client.pending_outbox_without_capability().unwrap().len(), 1);
    }

    #[test]
    fn group_cannot_be_addressed_as_one_recipient() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let conversation = ConversationId::new();
        {
            let store = client.lock().unwrap();
            for member in ["+15551234567", "+15557654321"] {
                store.conn.execute(
                    "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                    params![conversation.to_string(), member],
                ).unwrap();
            }
        }
        let mut send = command(Uuid::new_v4(), "single", "hello", route(), conversation);
        send.recipients = vec!["+15551234567".into()];
        assert_eq!(
            client.queue_mcp_command(send).unwrap_err(),
            Error::GroupMembersChanged
        );
    }

    #[test]
    fn address_index_evicts_unmapped_carrier_groups() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let group = ConversationId::new();
        let single = ConversationId::new();
        client
            .queue_mms(
                OutgoingMms {
                    conversation_id: group,
                    recipients: vec!["+14155552671".into(), "+14155552672".into()],
                    body: "group".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                route(),
            )
            .unwrap();
        let store = client.lock().unwrap();
        index_address(&store.conn, "+15551234567", group).unwrap();
        let count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM addresses", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        store
            .conn
            .execute(
                "INSERT INTO addresses(address,conversation_id) VALUES(?,?)",
                params!["+15551234567", group.to_string()],
            )
            .unwrap();
        index_address(&store.conn, "+15551234567", single).unwrap();
        let holder: String = store
            .conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                ["+15551234567"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(holder, single.to_string());
    }

    #[test]
    fn mcp_refuses_to_convert_existing_one_to_one_into_group() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let conversation = ConversationId::new();
        let grant = Uuid::new_v4();
        client
            .queue_mcp_command(command(grant, "initial", "hello", route(), conversation))
            .unwrap();
        let mut group = command(grant, "group-target", "hello", route(), conversation);
        group.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        group.expected_transport = Transport::Mms;
        let before = client.pending_outbox_without_capability().unwrap().len();
        assert_eq!(
            client.queue_mcp_command(group.clone()).unwrap_err(),
            Error::InvalidRequest("conversation is not a group")
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            before
        );
        let store = client.lock().unwrap();
        let roster: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM conversation_group_members WHERE conversation_id=?",
                [conversation.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let receipts: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_command_receipts WHERE grant_id=? AND idempotency_key=?",
                params![grant.to_string(), group.idempotency_key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((roster, receipts), (0, 0));
    }

    #[test]
    fn legacy_group_rejects_bad_rosters_and_capture_splits_polluted_index() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(
            dir.path().join("legacy.db"),
            VaultId::new(),
            DeviceId::new(),
        );
        let conversation = ConversationId::new();
        client
            .queue_mms(
                OutgoingMms {
                    conversation_id: conversation,
                    recipients: vec!["+14155552671".into(), "+14155552672".into()],
                    body: "group".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                route(),
            )
            .unwrap();
        let before = client.pending_outbox_without_capability().unwrap().len();
        let grant = Uuid::new_v4();
        let mut single = command(grant, "one", "hello", route(), conversation);
        single.recipients = vec!["not canonical".into()];
        assert_eq!(
            client.queue_mcp_command(single.clone()).unwrap_err(),
            Error::GroupMembersChanged
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &single.tool,
                    &single.idempotency_key,
                    &single.request_hash
                )
                .unwrap(),
            None
        );
        let mut wrong = command(grant, "wrong", "hello", route(), conversation);
        wrong.recipients = vec!["+14155552671".into(), "+14155552673".into()];
        wrong.expected_transport = Transport::Mms;
        assert_eq!(
            client.queue_mcp_command(wrong.clone()).unwrap_err(),
            Error::GroupMembersChanged
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &wrong.tool,
                    &wrong.idempotency_key,
                    &wrong.request_hash
                )
                .unwrap(),
            None
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            before
        );
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
                    params!["+14155552671", conversation.to_string()],
                )
                .unwrap();
        }
        let incoming = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155552671".into(),
                body: "hello".into(),
                provider_message_id: Some("legacy-split".into()),
                imported: false,
            })
            .unwrap();
        assert_ne!(incoming.conversation_id, conversation);
        let store = client.lock().unwrap();
        let holder: String = store
            .conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                ["+14155552671"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(holder, incoming.conversation_id.to_string());
    }

    #[test]
    fn address_index_and_linked_group_mcp_enforce_protection_and_replay() {
        let dir = tempfile::TempDir::new().unwrap();
        let vault = VaultId::new();
        let owner_gateway = DeviceId::new();
        let other_gateway = DeviceId::new();
        let desktop_device = DeviceId::new();
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let root = derive_root_key("mcp commands test phrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("mcp.db"),
                vault_id: vault,
                device_id: desktop_device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "mcp commands test phrase")
            .unwrap();
        let gateway = Client::open(
            ClientConfig {
                database_path: dir.path().join("gateway.db"),
                vault_id: vault,
                device_id: owner_gateway,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        gateway
            .unlock(&profile, &header, "mcp commands test phrase")
            .unwrap();
        let single = ConversationId::new();

        // 1. Mixed-history 1:1 thread (two separate 1:1 SMS messages: counterparts=2, has_group=0)
        // must never be treated as a group holder and evicted.
        let mixed = ConversationId::new();
        for (addr, pid) in [("+14155552671", "m1"), ("+14155552672", "m2")] {
            client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(mixed),
                    sender_address: addr.into(),
                    body: "one-to-one".into(),
                    provider_message_id: Some(pid.into()),
                    imported: false,
                })
                .unwrap();
        }
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
                    params!["+14155552671", mixed.to_string()],
                )
                .unwrap();
            index_address(&store.conn, "+14155552671", single).unwrap();
            let holder: String = store
                .conn
                .query_row(
                    "SELECT conversation_id FROM addresses WHERE address=?",
                    ["+14155552671"],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(holder, mixed.to_string());
        }

        // 2. Link-protected holders (link mirror and eligible projection) keep their index entries
        // even if they also hold carrier MMS rows.
        for (idx, addr, use_mirror) in [
            (ConversationId::new(), "+14155552673", true),
            (ConversationId::new(), "+14155552674", false),
        ] {
            client
                .queue_mms(
                    OutgoingMms {
                        conversation_id: idx,
                        recipients: vec![addr.into(), "+14155552675".into()],
                        body: "mms".into(),
                        attachment_ids: vec![],
                        subject: None,
                    },
                    route(),
                )
                .unwrap();
            let store = client.lock().unwrap();
            if use_mirror {
                store
                    .conn
                    .execute(
                        "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,conflicted,recorded_at_ms) VALUES('m',?,'link','msg',0,1)",
                        [idx.to_string()],
                    )
                    .unwrap();
            } else {
                store
                    .conn
                    .execute(
                        "INSERT INTO rcs_link_eligibility_projection(gateway_device_id,conversation_id,eligibility,feature_bits,mapping_revision,observed_at_ms,producer_sequence) VALUES(?,?,'eligible',1,1,1,1)",
                        params![owner_gateway.to_string(), idx.to_string()],
                    )
                    .unwrap();
            }
            store
                .conn
                .execute(
                    "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
                    params![addr, idx.to_string()],
                )
                .unwrap();
            index_address(&store.conn, addr, single).unwrap();
            let holder: String = store
                .conn
                .query_row(
                    "SELECT conversation_id FROM addresses WHERE address=?",
                    [addr],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(holder, idx.to_string());
        }

        // 3. Linked-group MCP routing checks, expected_member_revision storage, and replay after withdrawal.
        let group = ConversationId::new();
        {
            let store = client.lock().unwrap();
            for member in ["+14155552671", "+14155552672"] {
                store
                    .conn
                    .execute(
                        "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                        params![group.to_string(), member],
                    )
                    .unwrap();
            }
            store
                .conn
                .execute(
                    "INSERT INTO conversation_group_meta(conversation_id,name,name_logical_revision,name_writer_device_id,members_logical_revision,members_writer_device_id,member_revision,observed_at_ms,source) VALUES(?,'Group',1,?,1,?,7,1000,'link')",
                    params![
                        group.to_string(),
                        owner_gateway.to_string(),
                        owner_gateway.to_string()
                    ],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES(?,'g-linked',?,'live',7,'digest',1000,'tok',1000,1000)",
                    params![group.to_string(), owner_gateway.to_string()],
                )
                .unwrap();
        }
        let grant = Uuid::new_v4();
        let owner_route = GatewayRoute::Carrier {
            gateway_device_id: owner_gateway,
            subscription_id: "sim-1".into(),
        };
        let other_route = GatewayRoute::Carrier {
            gateway_device_id: other_gateway,
            subscription_id: "sim-1".into(),
        };
        let before = client.pending_outbox_without_capability().unwrap().len();

        let mut wrong_owner = command(grant, "wrong-owner", "hi", other_route, group);
        wrong_owner.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        wrong_owner.expected_transport = Transport::Mms;
        assert_eq!(
            client.queue_mcp_command(wrong_owner.clone()).unwrap_err(),
            Error::InvalidRequest("group route")
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &wrong_owner.tool,
                    &wrong_owner.idempotency_key,
                    &wrong_owner.request_hash
                )
                .unwrap(),
            None
        );

        let mut mismatched = command(grant, "bad-roster", "hi", owner_route.clone(), group);
        mismatched.recipients = vec!["+14155552671".into(), "+14155552673".into()];
        mismatched.expected_transport = Transport::Mms;
        assert_eq!(
            client.queue_mcp_command(mismatched.clone()).unwrap_err(),
            Error::GroupMembersChanged
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &mismatched.tool,
                    &mismatched.idempotency_key,
                    &mismatched.request_hash
                )
                .unwrap(),
            None
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            before
        );

        let mut valid = command(grant, "valid-group", "hi", owner_route.clone(), group);
        valid.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        valid.expected_transport = Transport::Mms;
        let queued = client.queue_mcp_command(valid.clone()).unwrap();
        let envelope = client
            .pending_outbox_without_capability()
            .unwrap()
            .into_iter()
            .find(|env| env.envelope_id == queued.envelope_id)
            .unwrap();
        assert_eq!(
            gateway.ingest(&envelope, Cursor(1)).unwrap(),
            IngestResult::Journaled
        );
        assert_eq!(gateway.apply_pending(100).unwrap().applied, 1);
        {
            let gw_store = gateway.lock().unwrap();
            let fields = crate::rcs_group::send_fields(&gw_store.conn, queued.command_id).unwrap();
            assert_eq!(fields.expected_member_revision, Some(7));
            assert!(fields.group_create.is_none());
        }
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "UPDATE rcs_group_mapping SET state='withdrawn' WHERE conversation_id=?",
                    [group.to_string()],
                )
                .unwrap();
        }
        assert_eq!(client.queue_mcp_command(valid).unwrap(), queued);

        let after_valid = client.pending_outbox_without_capability().unwrap().len();
        let mut after_withdraw = command(grant, "withdrawn", "hi", owner_route, group);
        after_withdraw.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        after_withdraw.expected_transport = Transport::Mms;
        assert_eq!(
            client
                .queue_mcp_command(after_withdraw.clone())
                .unwrap_err(),
            Error::InvalidRequest("group withdrawn")
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &after_withdraw.tool,
                    &after_withdraw.idempotency_key,
                    &after_withdraw.request_hash
                )
                .unwrap(),
            None
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            after_valid
        );
    }

    #[test]
    fn sms_hot_path_legacy_group_check_is_constant_over_history_and_unresolved_backlog() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("budget.db");
        let vault = VaultId::new();
        let device = DeviceId::new();
        let client = opened(path.clone(), vault, device);
        let thread = ConversationId::new();
        for seq in 1..=25 {
            client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(thread),
                    sender_address: "+14155552671".into(),
                    body: format!("sms-{seq}"),
                    provider_message_id: Some(format!("sms-{seq}")),
                    imported: false,
                })
                .unwrap();
        }
        let thread_str = thread.to_string();
        let summary_unresolved_sql = "WITH ids(id) AS (SELECT ?1 UNION SELECT source_id FROM conversation_merges WHERE target_id=?1)
            SELECT COALESCE(SUM(u.unresolved_count), 0)
            FROM conversation_unresolved_counts u
            WHERE u.conversation_id IN ids
              AND u.generation = COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='conversation_mms_generation'), 0)";
        let measure_steps = |conn: &rusqlite::Connection, expected: i64| -> i32 {
            let mut stmt = conn.prepare(summary_unresolved_sql).unwrap();
            let count: i64 = stmt.query_row([&thread_str], |r| r.get(0)).unwrap();
            assert_eq!(count, expected);
            assert_eq!(stmt.get_status(rusqlite::StatementStatus::FullscanStep), 0);
            stmt.get_status(rusqlite::StatementStatus::VmStep)
        };
        let steps_400;
        {
            let mut store = client.lock().unwrap();
            let tx = store.conn.transaction().unwrap();
            let mut insert_msg = tx.prepare(
                "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?1,?2,?2,?3,?4,'{}',0,1)",
            ).unwrap();
            let mut insert_cc = tx.prepare(
                "INSERT INTO conversation_counterparts(conversation_id,canonical_address,counterparts,carrier_only,has_group,message_count) VALUES(?,NULL,1,1,0,1)",
            ).unwrap();
            let mut insert_ccm = tx.prepare(
                "INSERT INTO conversation_counterpart_messages(message_id,unresolved,generation,conversation_id) VALUES(?,1,0,?)",
            ).unwrap();
            for idx in 0..400u32 {
                let unrelated = ConversationId::new().to_string();
                let mid = format!("unrelated-{idx}");
                insert_msg
                    .execute(params![mid, unrelated, device.to_string(), idx + 1])
                    .unwrap();
                insert_cc.execute([&unrelated]).unwrap();
                insert_ccm.execute(params![mid, unrelated]).unwrap();
            }
            for idx in 0..400u32 {
                let mid = format!("same-thread-mms-{idx}");
                insert_msg
                    .execute(params![mid, thread_str, device.to_string(), 10_000 + idx])
                    .unwrap();
                insert_ccm.execute(params![mid, thread_str]).unwrap();
            }
            drop(insert_msg);
            drop(insert_cc);
            drop(insert_ccm);
            // Corrupt an older message in `thread`: the O(1) summary path must never scan or decode it.
            tx.execute(
                "UPDATE messages SET payload='{\"corrupt\":true}' WHERE conversation_id=? AND provider_message_id='sms-1'",
                [&thread_str],
            )
            .unwrap();
            // Seed an unindexed whitespace international alias to also verify backfill on reopen.
            tx.execute_batch(
                "DELETE FROM address_international_aliases;
                 DELETE FROM metadata WHERE k='address_international_aliases_v1';",
            )
            .unwrap();
            tx.execute(
                "INSERT INTO addresses(address,conversation_id) VALUES(?,?)",
                params!["  \t+1 (202) 555-0123", &thread_str],
            )
            .unwrap();
            tx.commit().unwrap();

            assert!(
                !crate::rcs_group::is_legacy_carrier_group_conversation(&store.conn, thread)
                    .unwrap()
            );

            let plan = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {summary_unresolved_sql}"))
                .unwrap()
                .query_map([&thread_str], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .join("\n");
            assert!(plan.contains("conversation_unresolved_counts"), "{plan}");
            steps_400 = measure_steps(&store.conn, 400);
            assert!(steps_400 < 100, "steps_400={steps_400}\n{plan}");

            let tx = store.conn.transaction().unwrap();
            let mut insert_msg = tx.prepare(
                "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?1,?2,?2,?3,?4,'{}',0,1)",
            ).unwrap();
            let mut insert_ccm = tx.prepare(
                "INSERT INTO conversation_counterpart_messages(message_id,unresolved,generation,conversation_id) VALUES(?,1,0,?)",
            ).unwrap();
            for idx in 400..2000u32 {
                let mid = format!("same-thread-mms-{idx}");
                insert_msg
                    .execute(params![mid, thread_str, device.to_string(), 10_000 + idx])
                    .unwrap();
                insert_ccm.execute(params![mid, thread_str]).unwrap();
            }
            drop(insert_msg);
            drop(insert_ccm);
            // Force reopen to also backfill conversation_unresolved_counts from existing rows.
            tx.execute_batch(
                "DELETE FROM conversation_unresolved_counts;
                 DELETE FROM metadata WHERE k='conversation_unresolved_counts_v1';",
            )
            .unwrap();
            tx.commit().unwrap();
        }
        drop(client);
        let reopened = Client::open(
            ClientConfig {
                database_path: path,
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        {
            let store = reopened.lock().unwrap();
            let steps_2000 = measure_steps(&store.conn, 2000);
            assert_eq!(steps_2000, steps_400, "steps_2000={steps_2000}");
            assert!(
                !crate::rcs_group::is_legacy_carrier_group_conversation(&store.conn, thread)
                    .unwrap()
            );
            let canonical: String = store
                .conn
                .query_row(
                    "SELECT canonical_e164 FROM address_international_aliases WHERE address=?",
                    ["  \t+1 (202) 555-0123"],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(canonical, "+12025550123");
        }
        reopened
            .capture_incoming(IncomingSms {
                conversation_id: Some(thread),
                sender_address: "+14155552671".into(),
                body: "sms-after-reopen".into(),
                provider_message_id: Some("sms-after-reopen".into()),
                imported: false,
            })
            .unwrap();
    }

    #[test]
    fn pre_v64_populated_upgrade_reaches_fast_path_with_unresolved_mms() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("pre-v64.db");
        let vault = VaultId::new();
        let device = DeviceId::new();
        let client = opened(path.clone(), vault, device);
        let thread = ConversationId::new();
        for seq in 1..=2 {
            client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(thread),
                    sender_address: "+14155552671".into(),
                    body: format!("sms-{seq}"),
                    provider_message_id: Some(format!("sms-{seq}")),
                    imported: false,
                })
                .unwrap();
        }
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: Some(thread),
                sender_address: "+14155552671".into(),
                body: "unresolved-mms".into(),
                provider_message_id: Some("mms-u".into()),
                imported: true,
                attachment_ids: vec![],
                recipients: vec!["+14155552672".into()],
                subject: None,
            })
            .unwrap();
        let cache = client.export_native_key_cache(1).unwrap();
        {
            let store = client.lock().unwrap();
            let dirty_triggers: Vec<String> = store
                .conn
                .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND name LIKE 'conversation_unmerge_dirty_%'")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            for trigger in dirty_triggers {
                store
                    .conn
                    .execute_batch(&format!("DROP TRIGGER {trigger}"))
                    .unwrap();
            }
            store
                .conn
                .execute_batch(
                    "DROP TABLE IF EXISTS conversation_unmerge_dirty;
                     DROP TRIGGER IF EXISTS messages_effective_default;
                     DROP TRIGGER IF EXISTS conversation_counts_insert;
                     DROP TRIGGER IF EXISTS conversation_counts_delete;
                     DROP TRIGGER IF EXISTS conversation_processed_insert;
                     DROP TRIGGER IF EXISTS conversation_processed_delete;
                     DROP TRIGGER IF EXISTS conversation_own_address_insert;
                     DROP TRIGGER IF EXISTS conversation_own_address_update;
                     DROP TRIGGER IF EXISTS conversation_unresolved_counts_insert;
                     DROP TRIGGER IF EXISTS conversation_unresolved_counts_delete;
                     DROP TRIGGER IF EXISTS conversation_unresolved_counts_update;
                     DROP TABLE IF EXISTS conversation_merges;
                     DROP TABLE IF EXISTS conversation_merge_jobs;
                     DROP TABLE IF EXISTS conversation_merge_job_members;
                     DROP TABLE IF EXISTS conversation_counterparts;
                     DROP TABLE IF EXISTS conversation_counterpart_messages;
                     DROP TABLE IF EXISTS conversation_message_counts;
                     DROP TABLE IF EXISTS conversation_unresolved_counts;
                     DELETE FROM metadata WHERE k IN ('conversation_counterpart_cursor','conversation_unresolved_counts_v1','conversation_unmerge_dirty_v1','conversation_merge_rcs_one_to_one_v1','conversation_merge_dirty');
                     UPDATE messages SET effective_conversation_id='';
                     UPDATE schema_meta SET version=63;",
                )
                .unwrap();
        }
        drop(client);

        let upgraded = Client::open(
            ClientConfig {
                database_path: path,
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        upgraded.import_native_key_cache(&cache).unwrap();
        while upgraded.converge_conversations(100).unwrap() {}
        {
            let store = upgraded.lock().unwrap();
            let thread_str = thread.to_string();
            let (total, processed): (i64, i64) = store
                .conn
                .query_row(
                    "SELECT total, processed FROM conversation_message_counts WHERE conversation_id=?",
                    [&thread_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!((total, processed), (3, 2));
            let unresolved_count: i64 = store
                .conn
                .query_row(
                    "SELECT unresolved_count FROM conversation_unresolved_counts WHERE conversation_id=? AND generation=0",
                    [&thread_str],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(unresolved_count, 1);
            // Corrupt `sms-1` after convergence: the fast path must resolve without scanning/decoding messages.
            store
                .conn
                .execute(
                    "UPDATE messages SET payload='{\"corrupt\":true}' WHERE conversation_id=? AND provider_message_id='sms-1'",
                    [&thread_str],
                )
                .unwrap();
            assert!(
                !crate::rcs_group::is_legacy_carrier_group_conversation(&store.conn, thread)
                    .unwrap()
            );
        }
        upgraded
            .capture_incoming(IncomingSms {
                conversation_id: Some(thread),
                sender_address: "+14155552671".into(),
                body: "sms-3".into(),
                provider_message_id: Some("sms-3".into()),
                imported: false,
            })
            .unwrap();
    }

    #[test]
    fn pending_merge_target_with_legacy_or_synced_roster_refuses_mcp_group_send_without_mutation() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(
            dir.path().join("pending-merge.db"),
            VaultId::new(),
            DeviceId::new(),
        );
        let target_legacy = ConversationId::new();
        let source_legacy = ConversationId::new();
        client
            .queue_mms(
                OutgoingMms {
                    conversation_id: target_legacy,
                    recipients: vec!["+14155552671".into(), "+14155552672".into()],
                    body: "legacy-group".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                route(),
            )
            .unwrap();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor,state,member_id) VALUES(?,?,0,'moving','')",
                    params![source_legacy.to_string(), target_legacy.to_string()],
                )
                .unwrap();
        }
        let grant = Uuid::new_v4();
        let mut legacy_cmd = command(grant, "legacy-pending", "hello", route(), target_legacy);
        legacy_cmd.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        legacy_cmd.expected_transport = Transport::Mms;
        let outbox_before = client.pending_outbox_without_capability().unwrap().len();
        assert_eq!(
            client.queue_mcp_command(legacy_cmd.clone()).unwrap_err(),
            Error::InvalidRequest("conversation is not a group")
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &legacy_cmd.tool,
                    &legacy_cmd.idempotency_key,
                    &legacy_cmd.request_hash
                )
                .unwrap(),
            None
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            outbox_before
        );
        {
            let store = client.lock().unwrap();
            let roster: i64 = store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM conversation_group_members WHERE conversation_id=?",
                    [target_legacy.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(roster, 0);
        }

        let target_synced = ConversationId::new();
        let source_synced = ConversationId::new();
        let mut synced_first = command(grant, "synced-initial", "first", route(), target_synced);
        synced_first.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        synced_first.expected_transport = Transport::Mms;
        let receipt = client.queue_mcp_command(synced_first.clone()).unwrap();
        let outbox_after_first = client.pending_outbox_without_capability().unwrap().len();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor,state,member_id) VALUES(?,?,0,'moving','')",
                    params![source_synced.to_string(), target_synced.to_string()],
                )
                .unwrap();
        }
        assert_eq!(client.queue_mcp_command(synced_first).unwrap(), receipt);
        let mut synced_second = command(grant, "synced-pending", "second", route(), target_synced);
        synced_second.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        synced_second.expected_transport = Transport::Mms;
        assert_eq!(
            client.queue_mcp_command(synced_second.clone()).unwrap_err(),
            Error::InvalidRequest("conversation is not a group")
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &synced_second.tool,
                    &synced_second.idempotency_key,
                    &synced_second.request_hash
                )
                .unwrap(),
            None
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            outbox_after_first
        );
        let store = client.lock().unwrap();
        let members: Vec<String> = store
            .conn
            .prepare(
                "SELECT canonical_address FROM conversation_group_members WHERE conversation_id=? ORDER BY canonical_address",
            )
            .unwrap()
            .query_map([target_synced.to_string()], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            members,
            vec!["+14155552671".to_string(), "+14155552672".to_string()]
        );
    }

    #[test]
    fn mid_unmerge_linked_child_does_not_authorize_group_roster_on_survivor() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(
            dir.path().join("unmerge.db"),
            VaultId::new(),
            DeviceId::new(),
        );
        let survivor: ConversationId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let child: ConversationId = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
        client
            .queue_mms(
                OutgoingMms {
                    conversation_id: child,
                    recipients: vec!["+14155552671".into(), "+14155552672".into()],
                    body: "child-group".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                route(),
            )
            .unwrap();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "UPDATE messages SET effective_conversation_id=?1 WHERE conversation_id=?2",
                    params![survivor.to_string(), child.to_string()],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,conflicted,recorded_at_ms) VALUES('m-child',?,'link','msg',0,1)",
                    [child.to_string()],
                )
                .unwrap();
            // begin_unmerge removes conversation_merges and creates a reverting merge job before moving rows.
            store
                .conn
                .execute(
                    "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor,state,member_id) VALUES(?,?,0,'reverting','')",
                    params![child.to_string(), survivor.to_string()],
                )
                .unwrap();
        }
        let grant = Uuid::new_v4();
        let mut group = command(grant, "mid-unmerge", "hello", route(), survivor);
        group.recipients = vec!["+14155552671".into(), "+14155552672".into()];
        group.expected_transport = Transport::Mms;
        let before = client.pending_outbox_without_capability().unwrap().len();
        assert_eq!(
            client.queue_mcp_command(group.clone()).unwrap_err(),
            Error::InvalidRequest("conversation is not a group")
        );
        assert_eq!(
            client
                .lookup_mcp_command(
                    grant,
                    &group.tool,
                    &group.idempotency_key,
                    &group.request_hash
                )
                .unwrap(),
            None
        );
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            before
        );
        let store = client.lock().unwrap();
        let roster: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM conversation_group_members WHERE conversation_id=?",
                [survivor.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(roster, 0);
    }

    #[test]
    fn discard_keeps_the_attachment_recoverable_when_ciphertext_unlink_fails() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let source = dir.path().join("image.bin");
        std::fs::write(&source, b"prepared image").unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "image.png")
            .unwrap();
        let cipher_path = {
            let store = client.lock().unwrap();
            crate::media::cipher_path(&store.media_dir, attachment.attachment_id)
        };
        std::fs::remove_file(&cipher_path).unwrap();
        std::fs::create_dir(&cipher_path).unwrap();

        assert_eq!(
            client.discard_unreferenced_attachment(attachment.attachment_id),
            Err(Error::Storage)
        );
        assert!(client.attachment_info(attachment.attachment_id).is_ok());

        std::fs::remove_dir(&cipher_path).unwrap();
        assert!(
            client
                .discard_unreferenced_attachment(attachment.attachment_id)
                .unwrap()
        );
    }

    #[test]
    fn discard_delete_failure_leaves_a_non_reusable_cleanup_intent_after_reopen() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("mcp.db");
        let vault = VaultId::new();
        let device = DeviceId::new();
        let client = opened(path.clone(), vault, device);
        let source = dir.path().join("image.bin");
        std::fs::write(&source, b"prepared image").unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "image.png")
            .unwrap();
        let downloaded = dir.path().join("downloaded.ciphertext");
        let cipher_path = {
            let store = client.lock().unwrap();
            let path = crate::media::cipher_path(&store.media_dir, attachment.attachment_id);
            std::fs::copy(&path, &downloaded).unwrap();
            path
        };
        client
            .mark_attachment_uploaded(attachment.attachment_id, &Uuid::new_v4().to_string())
            .unwrap();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute_batch(&format!(
                    "CREATE TRIGGER fail_discard_delete BEFORE DELETE ON attachments WHEN OLD.attachment_id='{}' BEGIN SELECT RAISE(ABORT, 'forced delete failure'); END;",
                    attachment.attachment_id
                ))
                .unwrap();
        }
        assert_eq!(
            client.discard_unreferenced_attachment(attachment.attachment_id),
            Err(Error::Database)
        );
        let cache = client.export_native_key_cache(1).unwrap();
        drop(client);

        let client = Client::open(
            ClientConfig {
                database_path: path,
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        client.import_native_key_cache(&cache).unwrap();
        assert_eq!(
            client
                .attachment_info(attachment.attachment_id)
                .unwrap()
                .state,
            AttachmentState::PendingDownload
        );
        assert!(
            client
                .open_native_plaintext(attachment.attachment_id)
                .is_err()
        );
        {
            let store = client.lock().unwrap();
            let inventory: (i64, i64) = store
                .conn
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM attachments WHERE attachment_id=?), (SELECT COUNT(*) FROM attachment_cleanup_intents WHERE attachment_id=?)",
                    params![attachment.attachment_id.to_string(), attachment.attachment_id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(inventory, (1, 1));
        }
        assert!(client.pending_downloads().unwrap().is_empty());
        assert!(matches!(
            client.request_attachment_download(attachment.attachment_id),
            Err(Error::InvalidMedia)
        ));
        assert!(matches!(
            client.install_downloaded_attachment(attachment.attachment_id, &downloaded),
            Err(Error::InvalidMedia)
        ));
        assert!(!cipher_path.exists());
        let mut reuse = command(
            Uuid::new_v4(),
            "discarded-attachment",
            "retry",
            route(),
            ConversationId::new(),
        );
        reuse.attachment_ids = vec![attachment.attachment_id];
        reuse.expected_transport = Transport::Mms;
        reuse.recipients.push("15557654321".into());
        assert!(matches!(
            client.queue_mcp_command(reuse),
            Err(Error::InvalidRequest(_))
        ));
        assert_eq!(client.pending_outbox_without_capability().unwrap().len(), 0);
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute_batch("DROP TRIGGER fail_discard_delete")
                .unwrap();
        }
        assert!(
            client
                .discard_unreferenced_attachment(attachment.attachment_id)
                .unwrap()
        );
        let store = client.lock().unwrap();
        let inventory: (i64, i64) = store
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM attachments WHERE attachment_id=?), (SELECT COUNT(*) FROM attachment_cleanup_intents WHERE attachment_id=?)",
                params![attachment.attachment_id.to_string(), attachment.attachment_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(inventory, (0, 0));
    }

    #[test]
    fn version_45_reopen_adds_cleanup_intents_without_losing_attachment_or_message() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("mcp.db");
        let vault = VaultId::new();
        let device = DeviceId::new();
        let client = opened(path.clone(), vault, device);
        let source = dir.path().join("image.bin");
        std::fs::write(&source, b"prepared image").unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "image.png")
            .unwrap();
        client
            .queue_mcp_command(command(
                Uuid::new_v4(),
                "schema-45",
                "preserve this message",
                route(),
                ConversationId::new(),
            ))
            .unwrap();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute_batch(
                    "DROP TABLE attachment_cleanup_intents;
                     UPDATE schema_meta SET version=45;",
                )
                .unwrap();
        }
        drop(client);

        let reopened = Client::open(
            ClientConfig {
                database_path: path,
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let store = reopened.lock().unwrap();
        let state: String = store
            .conn
            .query_row(
                "SELECT state FROM attachments WHERE attachment_id=?",
                params![attachment.attachment_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let inventory: (i64, i64, i64) = store
            .conn
            .query_row(
                "SELECT (SELECT version FROM schema_meta), (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM attachment_cleanup_intents)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, AttachmentState::PendingUpload.code());
        assert_eq!(inventory, (SCHEMA_VERSION, 1, 0));
    }

    #[test]
    fn paused_install_cannot_promote_after_discard_delete_aborts() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = opened(
            directory.path().join("mcp.db"),
            VaultId::new(),
            DeviceId::new(),
        );
        let (attachment_id, cipher_path, downloaded) =
            pending_remote_attachment(&client, directory.path());
        let pause = crate::media::pause_install_before_promotion(attachment_id);
        let installer = client.clone();
        let installing = std::thread::spawn(move || {
            installer.install_downloaded_attachment(attachment_id, &downloaded)
        });
        pause.wait_until_entered();
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute_batch(&format!(
                    "CREATE TRIGGER fail_discard_delete BEFORE DELETE ON attachments WHEN OLD.attachment_id='{}' BEGIN SELECT RAISE(ABORT, 'forced delete failure'); END;",
                    attachment_id
                ))
                .unwrap();
        }
        assert_eq!(
            client.discard_unreferenced_attachment(attachment_id),
            Err(Error::Database)
        );
        pause.resume();
        assert_eq!(installing.join().unwrap(), Err(Error::InvalidMedia));
        assert!(!cipher_path.exists());
    }

    #[test]
    fn paused_install_cannot_publish_an_orphan_after_successful_discard() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = opened(
            directory.path().join("mcp.db"),
            VaultId::new(),
            DeviceId::new(),
        );
        let (attachment_id, cipher_path, downloaded) =
            pending_remote_attachment(&client, directory.path());
        let pause = crate::media::pause_install_before_promotion(attachment_id);
        let installer = client.clone();
        let installing = std::thread::spawn(move || {
            installer.install_downloaded_attachment(attachment_id, &downloaded)
        });
        pause.wait_until_entered();
        assert!(
            client
                .discard_unreferenced_attachment(attachment_id)
                .unwrap()
        );
        pause.resume();
        assert_eq!(installing.join().unwrap(), Err(Error::InvalidMedia));
        assert!(!cipher_path.exists());
        assert_eq!(client.attachment_info(attachment_id), Err(Error::NotFound));
    }

    #[test]
    fn paused_installer_adopts_available_media_without_removing_ciphertext() {
        let directory = tempfile::TempDir::new().unwrap();
        let client = opened(
            directory.path().join("mcp.db"),
            VaultId::new(),
            DeviceId::new(),
        );
        let (attachment_id, cipher_path, downloaded) =
            pending_remote_attachment(&client, directory.path());
        let pause = crate::media::pause_install_before_promotion(attachment_id);
        let installer = client.clone();
        let installing = std::thread::spawn(move || {
            installer.install_downloaded_attachment(attachment_id, &downloaded)
        });
        pause.wait_until_entered();
        assert!(
            client
                .install_downloaded_attachment(
                    attachment_id,
                    &directory.path().join("downloaded.ciphertext")
                )
                .is_ok()
        );
        pause.resume();
        assert_eq!(installing.join().unwrap(), Ok(()));
        assert!(cipher_path.exists());
        assert!(client.open_native_plaintext(attachment_id).is_ok());
    }

    #[test]
    fn one_recipient_text_in_an_mms_thread_is_plain_text() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let conversation_id = ConversationId::new();
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: Some(conversation_id),
                sender_address: "15551234567".into(),
                body: "picture message".into(),
                provider_message_id: Some("mms-1".into()),
                imported: false,
                attachment_ids: Vec::new(),
                recipients: vec!["15551234567".into()],
                subject: None,
            })
            .unwrap();

        assert_eq!(
            client.mcp_send_transport(&["15551234567".into()], "text", &[]),
            Transport::Sms
        );
    }

    #[test]
    fn a_text_too_long_for_sms_parts_is_mms() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let recipients = ["15551234567".to_owned()];
        // A flag is four UTF-16 units that one SMS part cannot split.
        let longest_sms = "🇺🇸".repeat(crate::MAX_SMS_TEXT_UTF16_UNITS / 4);
        let too_long = "🇺🇸".repeat(crate::MAX_SMS_TEXT_UTF16_UNITS / 4 + 1);

        assert_eq!(
            client.mcp_send_transport(&recipients, &longest_sms, &[]),
            Transport::Sms
        );
        assert_eq!(
            client.mcp_send_transport(&recipients, &too_long, &[]),
            Transport::Mms
        );
    }

    #[test]
    fn a_text_to_an_email_address_stays_mms() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());

        assert_eq!(
            client.mcp_send_transport(&["person@example.com".into()], "text", &[]),
            Transport::Mms
        );
    }

    #[test]
    fn reply_recipients_follow_message_direction_and_mms_participants() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let sms = client
            .capture_incoming(IncomingSms {
                conversation_id: Some(ConversationId::new()),
                sender_address: "15551234567".into(),
                body: "SMS".into(),
                provider_message_id: Some("sms-1".into()),
                imported: false,
            })
            .unwrap();
        let sms_recipients = client.reply_recipients(sms.message_id).unwrap();
        assert_eq!(sms_recipients, vec!["15551234567"]);
        assert_eq!(
            client.mcp_send_transport(&sms_recipients, "text", &[]),
            Transport::Sms
        );
        let mut reaction = command(
            Uuid::new_v4(),
            "sms-reaction",
            "✓",
            route(),
            sms.conversation_id,
        );
        reaction.recipients = sms_recipients;
        let pending_before = client.pending_outbox_without_capability().unwrap().len();
        let first = client.queue_mcp_command(reaction.clone()).unwrap();
        assert_eq!(client.queue_mcp_command(reaction).unwrap(), first);
        assert_eq!(
            client.pending_outbox_without_capability().unwrap().len(),
            pending_before + 1
        );

        let acquisition = client
            .begin_mms_acquisition(MmsAcquisitionInput {
                source: MmsSource {
                    source_generation: "test".into(),
                    subscription_id: "sim-1".into(),
                    provider_message_id: "mms-1".into(),
                    provider_thread_id: Some("thread-1".into()),
                },
                direction: Direction::Incoming,
                sender_address: Some("15551234567".into()),
                recipients: vec!["15550000000".into(), "15557654321".into()],
                subject: None,
                body: "MMS".into(),
                imported: false,
                observed_at_ms: 1,
                provider_read: None,
                transaction_id: None,
            })
            .unwrap();
        let mms = client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        client.set_mms_own_address("sim-1", "15550000000").unwrap();
        assert_eq!(
            client.reply_recipients(mms.message_id).unwrap(),
            vec!["15551234567", "15557654321"]
        );
        assert_eq!(
            client.mcp_send_transport(&["15551234567".into(), "15557654321".into()], "text", &[]),
            Transport::Mms
        );

        let outgoing = client
            .queue_mcp_command(command(
                Uuid::new_v4(),
                "outgoing",
                "outgoing",
                route(),
                ConversationId::new(),
            ))
            .unwrap();
        assert_eq!(
            client.reply_recipients(outgoing.message_id).unwrap(),
            vec!["15551234567"]
        );

        let conversation_id = ConversationId::new();
        let mut first_mms = command(
            Uuid::new_v4(),
            "first-mms",
            "first",
            route(),
            conversation_id,
        );
        first_mms.recipients.push("15557654321".into());
        first_mms.expected_transport = Transport::Mms;
        let first_mms = client.queue_mcp_command(first_mms).unwrap();
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: Some(conversation_id),
                sender_address: "15551234567".into(),
                body: "later MMS".into(),
                provider_message_id: Some("later-mms".into()),
                imported: false,
                attachment_ids: Vec::new(),
                recipients: vec!["15559876543".into()],
                subject: None,
            })
            .unwrap();
        let first_mms_recipients = client.reply_recipients(first_mms.message_id).unwrap();
        assert_eq!(first_mms_recipients, vec!["15551234567", "15557654321"]);
        assert_eq!(
            client.mcp_send_transport(&first_mms_recipients, "text", &[]),
            Transport::Mms
        );
    }

    #[test]
    fn replay_returns_receipt_before_rechecking_changed_transport() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = opened(dir.path().join("mcp.db"), VaultId::new(), DeviceId::new());
        let command = command(
            Uuid::new_v4(),
            "key",
            "body",
            route(),
            ConversationId::new(),
        );
        let first = client.queue_mcp_command(command.clone()).unwrap();
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: Some(command.conversation_id),
                sender_address: "15551234567".into(),
                body: "picture message".into(),
                provider_message_id: Some("mms-1".into()),
                imported: false,
                attachment_ids: Vec::new(),
                recipients: vec!["15551234567".into()],
                subject: None,
            })
            .unwrap();

        assert_eq!(client.queue_mcp_command(command).unwrap(), first);
    }
}
