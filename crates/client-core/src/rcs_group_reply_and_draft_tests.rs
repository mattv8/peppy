use super::*;
use peppy_crypto::create_vault_check_header;

fn open_unlocked_client(name: &str) -> (tempfile::TempDir, Client, DeviceId) {
    let directory = tempfile::TempDir::new().unwrap();
    let vault_id = VaultId::new();
    let device_id = DeviceId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join(name),
            vault_id,
            device_id,
        },
        DatabaseKey::new(&[77; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&profile, &header, "correct horse battery staple")
        .unwrap();
    (directory, client, device_id)
}

fn seed_linked_group(
    client: &Client,
    conversation_id: ConversationId,
    gateway: DeviceId,
    members: &[&str],
) {
    let store = client.lock().unwrap();
    store
            .conn
            .execute(
                "INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES(?,?,?,'live',1,'digest',1000,'1:1:1',1000,1000)",
                params![
                    conversation_id.to_string(),
                    format!("google-{conversation_id}"),
                    gateway.to_string()
                ],
            )
            .unwrap();
    store
            .conn
            .execute(
                "INSERT INTO conversation_group_meta(conversation_id,name,name_logical_revision,name_writer_device_id,members_logical_revision,members_writer_device_id,member_revision,observed_at_ms,source) VALUES(?,NULL,0,'',1,?,1,1000,'rcs')",
                params![conversation_id.to_string(), gateway.to_string()],
            )
            .unwrap();
    for member in members {
        store
                .conn
                .execute(
                    "INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?,?)",
                    params![conversation_id.to_string(), member],
                )
                .unwrap();
    }
}

#[test]
fn reply_recipients_refuses_message_merged_into_linked_group() {
    let (_dir, client, device_id) = open_unlocked_client("reply-merged-group.db");
    let merged_away = ConversationId::new();
    let survivor = ConversationId::new();
    let incoming = client
        .capture_incoming(IncomingSms {
            conversation_id: Some(merged_away),
            sender_address: "+15555550101".into(),
            body: "hello".into(),
            provider_message_id: Some("msg-1".into()),
            imported: false,
        })
        .unwrap();
    seed_linked_group(
        &client,
        survivor,
        device_id,
        &["+15555550101", "+15555550102"],
    );
    client
        .lock()
        .unwrap()
        .conn
        .execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            params![merged_away.to_string(), survivor.to_string()],
        )
        .unwrap();
    assert!(matches!(
        client.reply_recipients(incoming.message_id),
        Err(Error::InvalidRequest("group reply"))
    ));
}

#[test]
fn send_compose_draft_clears_recipients_only_for_linked_group() {
    let (_dir, client, device_id) = open_unlocked_client("send-clears-recipients.db");
    let group_draft = client
        .save_new_compose_draft(ComposeDraftUpdate {
            text: "hello group".into(),
            recipients: vec!["+15555550101".into(), "+15555550102".into()],
            attachment_ids: Vec::new(),
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: device_id,
                subscription_id: "sim-1".into(),
            }),
            group_name: None,
        })
        .unwrap();
    seed_linked_group(
        &client,
        group_draft.conversation_id,
        device_id,
        &["+15555550101", "+15555550102"],
    );
    client
        .send_compose_draft(group_draft.draft_id, group_draft.revision)
        .unwrap();
    let reloaded_group = client
        .compose_draft(group_draft.draft_id)
        .unwrap()
        .expect("cleared group draft row");
    assert!(reloaded_group.text.is_empty());
    assert!(reloaded_group.recipients.is_empty());

    let direct_draft = client
        .save_new_compose_draft(ComposeDraftUpdate {
            text: "hello direct".into(),
            recipients: vec!["+15555550101".into()],
            attachment_ids: Vec::new(),
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: device_id,
                subscription_id: "sim-1".into(),
            }),
            group_name: None,
        })
        .unwrap();
    client
        .send_compose_draft(direct_draft.draft_id, direct_draft.revision)
        .unwrap();
    let reloaded_direct = client
        .compose_draft(direct_draft.draft_id)
        .unwrap()
        .expect("cleared direct draft row");
    assert!(reloaded_direct.text.is_empty());
    assert_eq!(reloaded_direct.recipients, vec!["+15555550101"]);
}
