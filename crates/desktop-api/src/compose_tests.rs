use super::*;
use peppy_client_core::{
    ClientConfig, DatabaseKey, DraftPushOutcome, DraftTerminalReasonCore, IncomingSms,
    RemoteDraftChange, VaultId,
};
use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};

fn draft_with_reply(reply_to: Option<&str>) -> DraftInput {
    DraftInput {
        id: String::new(),
        conversation_id: String::new(),
        text: "reply".into(),
        recipient_ids: vec![],
        attachment_ids: vec![],
        gateway_id: None,
        sim_id: None,
        expected_revision: "1".into(),
        group_name: None,
        expected_member_revision: None,
        group_create_confirm_duplicate: None,
        reply_to: reply_to.map(str::to_owned),
    }
}

#[test]
fn draft_reply_target_parses_an_id_and_refuses_a_malformed_one() {
    let id = MessageId::new();
    assert!(matches!(
        draft_reply_target(&draft_with_reply(None)),
        Ok(None)
    ));
    assert!(matches!(
        draft_reply_target(&draft_with_reply(Some(&id.to_string()))),
        Ok(Some(parsed)) if parsed == id
    ));
    assert!(matches!(
        draft_reply_target(&draft_with_reply(Some("not-an-id"))),
        Err(ComposeError::Core(CoreError::InvalidRequest(
            "reply target id"
        )))
    ));
}

#[test]
fn reply_target_refusal_maps_to_the_composer_message() {
    assert!(is_reply_target_refusal(&CoreError::InvalidRequest(
        "reply target"
    )));
    assert!(!is_reply_target_refusal(&CoreError::InvalidRequest(
        "reply target id"
    )));
    assert!(matches!(
        reply_target_unavailable(),
        ComposeError::Ui {
            code: "reply-unavailable",
            ..
        }
    ));
}

#[test]
fn revision_strings_match_desktop_host_fixture() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../packages/contracts/fixtures/draft-cas.json"
    ))
    .unwrap();
    for case in fixture["revisionStrings"]["cases"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        match revision(input) {
            Ok(value) => assert_eq!(
                Some(value.to_string().as_str()),
                case["parsed"].as_str(),
                "input {input:?}"
            ),
            Err(ComposeError::Ui { code, .. }) => {
                assert_eq!(Some(code), case["error"].as_str(), "input {input:?}")
            }
            Err(_) => panic!("unexpected error for {input:?}"),
        }
    }
}

const PASSPHRASE: &str = "compose test passphrase";
const GATEWAY_ID: &str = "00000000-0000-4000-8000-000000000001";

struct Fixture {
    _directory: tempfile::TempDir,
    client: Client,
}

fn fixture() -> Fixture {
    fixture_for_device(DeviceId::new())
}

fn fixture_for_device(device_id: DeviceId) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let vault_id = VaultId::new();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("compose.db"),
            vault_id,
            device_id,
        },
        DatabaseKey::new(&[7; 32]).unwrap(),
    )
    .unwrap();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key(PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    client.unlock(&profile, &header, PASSPHRASE).unwrap();
    Fixture {
        _directory: directory,
        client,
    }
}

fn input(draft: &ComposeDraft) -> DraftInput {
    DraftInput {
        id: draft.draft_id.to_string(),
        conversation_id: draft.conversation_id.to_string(),
        text: draft.text.clone(),
        recipient_ids: draft.recipients.clone(),
        attachment_ids: draft
            .attachment_ids
            .iter()
            .map(ToString::to_string)
            .collect(),
        gateway_id: Some(GATEWAY_ID.into()),
        sim_id: Some("sim".into()),
        expected_revision: draft.revision.to_string(),
        group_name: None,
        expected_member_revision: None,
        group_create_confirm_duplicate: None,
        reply_to: None,
    }
}

fn saved_draft(client: &Client, recipients: Vec<&str>) -> ComposeDraft {
    let draft = client.recipientless_compose_draft().unwrap();
    client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "ready".into(),
                recipients: recipients.into_iter().map(str::to_owned).collect(),
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap()
}

const SPLIT_PEER: &str = "+12025550123";

fn split_conversations(fixture: &Fixture) -> (ConversationId, ConversationId) {
    let rcs = ConversationId::new();
    let sibling = ConversationId::new();
    for (conversation, provider) in [(rcs, "linked"), (sibling, "sibling")] {
        fixture
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: SPLIT_PEER.into(),
                body: provider.into(),
                provider_message_id: Some(provider.into()),
                imported: false,
            })
            .unwrap();
    }
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    let (id, payload): (String, String) = db
        .query_row(
            "SELECT id,payload FROM messages WHERE effective_conversation_id=?",
            [rcs.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    payload["transport"] = serde_json::json!("rcs");
    db.execute(
        "UPDATE messages SET payload=? WHERE id=?",
        rusqlite::params![payload.to_string(), id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO rcs_link_status_projection VALUES(?,'linked',1,1,1,1000,1,1,1)",
        [GATEWAY_ID],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
        rusqlite::params![format!("rcs_linked_since_v1/{GATEWAY_ID}"), "1000"],
    )
    .unwrap();
    db.execute("INSERT INTO rcs_link_eligibility_projection(gateway_device_id,conversation_id,eligibility,feature_bits,mapping_revision,observed_at_ms,producer_sequence) VALUES(?,?,'eligible',1,1,1000,1)",
        rusqlite::params![GATEWAY_ID, rcs.to_string()]).unwrap();
    assert_eq!(
        fixture
            .client
            .resolve_send_conversation_for_route(
                sibling,
                &[SPLIT_PEER.into()],
                &GatewayRoute::Carrier {
                    gateway_device_id: GATEWAY_ID.parse().unwrap(),
                    subscription_id: "sim".into()
                }
            )
            .unwrap(),
        rcs
    );
    (rcs, sibling)
}

fn split_draft(
    client: &Client,
    conversation: ConversationId,
    attachments: Vec<AttachmentId>,
) -> ComposeDraft {
    let draft = client.create_compose_draft(Some(conversation)).unwrap();
    client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "reply".into(),
                recipients: vec![SPLIT_PEER.into()],
                attachment_ids: attachments,
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: GATEWAY_ID.parse().unwrap(),
                    subscription_id: "sim".into(),
                }),
            },
        )
        .unwrap()
}

#[test]
fn split_send_again_reports_and_projects_the_copy_conversation() {
    let fixture = fixture();
    let (rcs, sibling) = split_conversations(&fixture);
    let old_phone = DeviceId::new();
    let original = fixture
        .client
        .queue_send(
            peppy_client_core::OutgoingSms {
                conversation_id: sibling,
                recipients: vec![SPLIT_PEER.into()],
                body: "original".into(),
            },
            GatewayRoute::Carrier {
                gateway_device_id: old_phone,
                subscription_id: "sim".into(),
            },
        )
        .unwrap();
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute("INSERT INTO send_status(command_id,producer_device_id,producer_sequence,state,status_at_ms,refusal_reason) VALUES(?,?,1,'failed_before_submission',NULL,NULL)",
        rusqlite::params![original.command_id.to_string(), old_phone.to_string()]).unwrap();
    let phones = [gateway(GatewayAvailability::Connected)];
    let result = send_again(
        &fixture.client,
        &SendAgainInput {
            message_id: original.message_id.to_string(),
            gateway_id: GATEWAY_ID.into(),
            sim_id: "sim".into(),
        },
        Some(&phones),
        &Default::default(),
    )
    .unwrap_or_else(|_| panic!("copy must send"));
    assert_eq!(result.conversation_id, Some(rcs.to_string()));
    let original = fixture
        .client
        .message_by_id(original.message_id)
        .unwrap()
        .unwrap();
    let recovery = crate::send_recovery_view(&fixture.client, &original, &Default::default())
        .unwrap()
        .unwrap();
    let expected =
        serde_json::json!({"messageId": result.message_id, "conversationId": rcs.to_string()});
    assert_eq!(serde_json::to_value(recovery.sent_again).unwrap(), expected);
    let view =
        crate::rcs_receive::message_view(&fixture.client, &original, vec![], &Default::default())
            .unwrap();
    assert_eq!(serde_json::to_value(view.sent_again).unwrap(), expected);
}

#[test]
fn split_draft_sends_report_the_effective_conversation() {
    let fixture = fixture();
    let (rcs, sibling) = split_conversations(&fixture);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let draft = split_draft(&fixture.client, sibling, vec![]);
    let result = send_draft(&fixture.client, &input(&draft), Some(&gateways))
        .unwrap_or_else(|_| panic!("split draft must send"));
    assert!(result.accepted);
    assert_eq!(result.conversation_id, Some(rcs.to_string()));
    let draft = split_draft(&fixture.client, rcs, vec![]);
    let result = send_draft(&fixture.client, &input(&draft), Some(&gateways))
        .unwrap_or_else(|_| panic!("same conversation draft must send"));
    assert!(result.accepted);
    assert_eq!(result.conversation_id, None);
}

#[test]
fn split_accepted_draft_reports_the_effective_conversation_on_replay() {
    let fixture = fixture();
    let (rcs, sibling) = split_conversations(&fixture);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let draft = split_draft(&fixture.client, sibling, vec![]);
    let ready = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&gateways),
    ));
    let draft_id = ready.id.parse().unwrap();
    mark_synced(&fixture.client, draft_id);
    let command = fixture
        .client
        .begin_draft_send(draft_id, ready.expected_revision.parse().unwrap(), None)
        .unwrap()
        .remote
        .unwrap()
        .command_id;
    for _ in 0..2 {
        let result = send_draft_accepted(&fixture.client, &ready, command)
            .unwrap_or_else(|_| panic!("accepted split draft must send"));
        assert!(result.accepted);
        assert_eq!(result.conversation_id, Some(rcs.to_string()));
    }
}

#[test]
fn split_rcs_media_preflight_ignores_the_mms_size_limit() {
    let fixture = fixture();
    let (rcs, sibling) = split_conversations(&fixture);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute(
        "UPDATE rcs_link_status_projection SET observed_at_ms=?",
        [now_ms],
    )
    .unwrap();
    db.execute(
        "UPDATE rcs_link_eligibility_projection SET observed_at_ms=?",
        [now_ms],
    )
    .unwrap();
    let source = fixture._directory.path().join("large.bin");
    std::fs::write(&source, vec![42; 98_304]).unwrap();
    let attachment = fixture
        .client
        .prepare_attachment(&source, "application/octet-stream", "large.bin")
        .unwrap();
    let draft = split_draft(&fixture.client, sibling, vec![attachment.attachment_id]);
    let mut phone = gateway(GatewayAvailability::Connected);
    phone.mms_max_bytes = Some(100);
    let snapshot = crate::rcs_status::snapshot_at(
        &fixture.client,
        &[phone.clone()],
        &Default::default(),
        crate::rcs_status::SnapshotAccess {
            active_conversation: Some(sibling),
            active_is_existing: true,
            roster_validated: true,
            unlocked: true,
            now_ms,
        },
    )
    .unwrap()
    .unwrap();
    assert!(
        snapshot
            .eligibilities
            .iter()
            .any(|p| p.conversation_id == rcs.to_string()
                && p.source_conversation_id == Some(sibling.to_string()))
    );
    assert_eq!(crate::rcs_status::typing_target(&snapshot, sibling), None);
    assert_eq!(crate::rcs_status::typing_target(&snapshot, rcs), None);
    let ready = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&[phone.clone()]),
    ));
    assert!(
        prepared_draft_send_parts(&fixture.client, &ready, Some(&[phone.clone()]))
            .unwrap_or_else(|_| panic!("RCS media must not be planned as MMS"))
            .is_none()
    );
    let sent = queue_prepared_draft_send(&fixture.client, &ready, Some(&[phone]))
        .unwrap_or_else(|_| panic!("RCS media must queue"));
    assert!(sent.accepted);
    assert!(sent.parts.is_none());
    assert_eq!(sent.conversation_id, Some(rcs.to_string()));
}

#[test]
fn split_eligible_sms_projection_allows_rcs_media_without_typing_redirect() {
    let fixture = fixture();
    let (rcs, sibling) = split_conversations(&fixture);
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    let (id, payload): (String, String) = db
        .query_row(
            "SELECT id,payload FROM messages WHERE effective_conversation_id=?",
            [rcs.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    payload["transport"] = serde_json::json!("sms");
    db.execute(
        "UPDATE messages SET payload=? WHERE id=?",
        rusqlite::params![payload.to_string(), id],
    )
    .unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    db.execute(
        "UPDATE rcs_link_status_projection SET observed_at_ms=?",
        [now_ms],
    )
    .unwrap();
    db.execute(
        "UPDATE rcs_link_eligibility_projection SET observed_at_ms=?",
        [now_ms],
    )
    .unwrap();
    assert_eq!(
        fixture.client.messages(rcs).unwrap()[0].payload.transport,
        Transport::Sms
    );
    let mut phone = gateway(GatewayAvailability::Connected);
    phone.mms_max_bytes = Some(100);
    let snapshot = crate::rcs_status::snapshot_at(
        &fixture.client,
        &[phone.clone()],
        &Default::default(),
        crate::rcs_status::SnapshotAccess {
            active_conversation: Some(sibling),
            active_is_existing: true,
            roster_validated: true,
            unlocked: true,
            now_ms,
        },
    )
    .unwrap()
    .unwrap();
    assert!(
        snapshot
            .eligibilities
            .iter()
            .any(|p| p.conversation_id == rcs.to_string()
                && p.source_conversation_id == Some(sibling.to_string())
                && p.eligibility == crate::rcs_status::RcsEligibilityState::Eligible)
    );
    assert_eq!(crate::rcs_status::typing_target(&snapshot, sibling), None);
    assert_eq!(crate::rcs_status::typing_target(&snapshot, rcs), None);
    let source = fixture._directory.path().join("oversized.bin");
    std::fs::write(&source, vec![42; 98_304]).unwrap();
    let attachment = fixture
        .client
        .prepare_attachment(&source, "application/octet-stream", "oversized.bin")
        .unwrap();
    let draft = split_draft(&fixture.client, sibling, vec![attachment.attachment_id]);
    let ready = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&[phone.clone()]),
    ));
    assert!(
        prepared_draft_send_parts(&fixture.client, &ready, Some(&[phone.clone()]))
            .unwrap_or_else(|_| panic!("RCS media must not be planned as MMS"))
            .is_none()
    );
    let sent = queue_prepared_draft_send(&fixture.client, &ready, Some(&[phone]))
        .unwrap_or_else(|_| panic!("RCS media must queue"));
    assert!(sent.accepted);
    assert!(sent.parts.is_none());
    assert_eq!(sent.conversation_id, Some(rcs.to_string()));
}

#[test]
fn compose_intent_adapters_normalize_and_check_draft_ownership() {
    let fixture = fixture();
    let captured = fixture
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("intent-adapter".into()),
            imported: false,
        })
        .unwrap();
    let begin = BeginComposeIntentInput {
        conversation_id: captured.conversation_id.to_string(),
        recipient_ids: vec!["+1 (415) 555-2671".into()],
    };
    let draft = begin_compose_intent(&fixture.client, &begin).ok().unwrap();
    assert_eq!(draft.recipient_ids, ["+14155552671"]);
    let mut end = EndComposeIntentInput {
        id: draft.id,
        conversation_id: ConversationId::new().to_string(),
        expected_revision: draft.revision,
        return_to_conversation_id: None,
    };
    assert!(matches!(
        end_compose_intent(&fixture.client, &end),
        Err(ComposeError::Ui {
            code: "invalid-draft",
            ..
        })
    ));
    end.conversation_id = captured.conversation_id.to_string();
    let result = end_compose_intent(&fixture.client, &end).ok().unwrap();
    assert_eq!(result.recipient_ids, ["+14155552671"]);
    assert_eq!(result.revision, end.expected_revision);
    assert!(
        !fixture
            .client
            .compose_draft_is_new(result.id.parse().unwrap())
            .unwrap()
    );
}

#[test]
fn group_member_change_adapter_rejects_invalid_input_and_returns_refusals() {
    use crate::group_member_change::{
        GroupMemberChangeInput, dismiss_group_member_change, request_group_member_change,
    };
    let fixture = fixture();
    let mut input = GroupMemberChangeInput {
        conversation_id: "bad".into(),
        action: "add".into(),
        member: "+14155552673".into(),
    };
    assert!(matches!(
        request_group_member_change(&fixture.client, &input),
        Err(ComposeError::Ui {
            code: "invalid-request",
            ..
        })
    ));
    input.conversation_id = ConversationId::new().to_string();
    input.action = "invalid".into();
    assert!(matches!(
        request_group_member_change(&fixture.client, &input),
        Err(ComposeError::Ui {
            code: "invalid-request",
            ..
        })
    ));
    input.action = "remove".into();
    let refusal = request_group_member_change(&fixture.client, &input)
        .ok()
        .unwrap();
    assert!(!refusal.accepted);
    assert_eq!(refusal.reason.as_deref(), Some("group_unavailable"));
    assert_eq!(
        serde_json::to_value(refusal).unwrap(),
        serde_json::json!({"accepted": false, "reason": "group_unavailable"})
    );
    assert!(matches!(
        dismiss_group_member_change(&fixture.client, "bad"),
        Err(ComposeError::Ui {
            code: "invalid-request",
            ..
        })
    ));
}

#[test]
fn group_name_change_adapter_rejects_invalid_input_and_returns_refusals() {
    use crate::group_name_change::{
        GroupNameChangeInput, dismiss_group_name_change, request_group_name_change,
    };
    let fixture = fixture();
    let mut input = GroupNameChangeInput {
        conversation_id: "bad".into(),
        name: "Weekend".into(),
    };
    assert!(matches!(
        request_group_name_change(&fixture.client, &input),
        Err(ComposeError::Ui {
            code: "invalid-request",
            ..
        })
    ));
    input.conversation_id = ConversationId::new().to_string();
    let refusal = request_group_name_change(&fixture.client, &input)
        .ok()
        .unwrap();
    assert!(!refusal.accepted);
    assert!(refusal.request_id.is_none());
    assert_eq!(refusal.reason.as_deref(), Some("group_unavailable"));
    assert_eq!(
        serde_json::to_value(refusal).unwrap(),
        serde_json::json!({"accepted": false, "reason": "group_unavailable"})
    );
    assert!(matches!(
        dismiss_group_name_change(&fixture.client, "bad"),
        Err(ComposeError::Ui {
            code: "invalid-request",
            ..
        })
    ));
}

#[test]
fn set_conversation_nickname_adapter_sets_and_clears_a_personal_nickname() {
    use crate::group_name_change::set_conversation_nickname;
    let fixture = fixture();
    let captured = fixture
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "hello".into(),
            provider_message_id: Some("nickname-adapter".into()),
            imported: false,
        })
        .unwrap();
    let conversation = captured.conversation_id;
    assert!(matches!(
        set_conversation_nickname(&fixture.client, "bad", Some("Mom".into())),
        Err(ComposeError::Ui {
            code: "invalid-request",
            ..
        })
    ));
    set_conversation_nickname(
        &fixture.client,
        &conversation.to_string(),
        Some("Mom".into()),
    )
    .ok()
    .unwrap();
    assert_eq!(
        fixture
            .client
            .conversation_nickname(conversation)
            .unwrap()
            .as_deref(),
        Some("Mom")
    );
    set_conversation_nickname(&fixture.client, &conversation.to_string(), None)
        .ok()
        .unwrap();
    assert_eq!(
        fixture.client.conversation_nickname(conversation).unwrap(),
        None
    );
}

#[test]
fn end_compose_intent_returns_historyless_draft_to_origin() {
    let fixture = fixture();
    let captured = fixture
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("intent-return".into()),
            imported: false,
        })
        .unwrap();
    let draft = saved_draft(&fixture.client, vec!["+14155552672"]);
    let result = end_compose_intent(
        &fixture.client,
        &EndComposeIntentInput {
            id: draft.draft_id.to_string(),
            conversation_id: draft.conversation_id.to_string(),
            expected_revision: draft.revision.to_string(),
            return_to_conversation_id: Some(captured.conversation_id.to_string()),
        },
    )
    .ok()
    .unwrap();
    assert_eq!(result.conversation_id, captured.conversation_id.to_string());
    assert_eq!(result.text, draft.text);
    assert!(result.recipient_ids.is_empty());
    assert!(
        !fixture
            .client
            .compose_draft_is_new(result.id.parse().unwrap())
            .unwrap()
    );
}

const OLD_ROSTER: [&str; 2] = ["+14155552671", "+14155552672"];
const NEW_ROSTER: [&str; 3] = ["+14155552671", "+14155552672", "+14155552673"];

fn group_snapshot(members: &[&str], revision: u64) -> String {
    use serde_json::json;
    let participants = std::iter::once(("+14155550100", true))
        .chain(members.iter().map(|member| (*member, false)))
        .map(|(number, own)| {
            json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number,
                "participant_id_present": true, "number_present": true,
                "visible": true, "self": own, "canonical_address": number,
                "canonical_address_present": true, "display_name": ""
            })
        })
        .collect::<Vec<_>>();
    json!({
        "code": "conversation_candidate_snapshot", "snapshot_token": format!("1:2:{revision}"),
        "generation": 1, "stream_epoch": 2, "revision": revision,
        "run_incarnation": "run", "pairing_evidence_id": "pairing", "complete": true,
        "conversations": [{
            "google_conversation_id": "group", "conversation_type": 2,
            "conversation_status": 1, "classification": "eligible", "group": true,
            "visible_non_self_count": members.len(), "last_message_ms": 1000,
            "participants": participants, "name": "Group", "is_group_chat": true,
            "read_only": false, "invisible_participant_count": 0, "member_digest": "digest"
        }]
    })
    .to_string()
}

/// A live RCS group whose reply draft still holds `OLD_ROSTER`, after the group changed to
/// `NEW_ROSTER` in a later snapshot. Returns the saved draft before any send preparation.
fn stale_roster_draft() -> (Fixture, ConversationId, ComposeDraft) {
    let fixture = fixture_for_device(GATEWAY_ID.parse().unwrap());
    let client = &fixture.client;
    let conversation = ConversationId::new();
    client
        .queue_mms(
            peppy_client_core::OutgoingMms {
                conversation_id: conversation,
                recipients: OLD_ROSTER.iter().map(|s| (*s).into()).collect(),
                body: "history".into(),
                attachment_ids: vec![],
                subject: None,
            },
            parse_route(GATEWAY_ID, "sim").ok().unwrap(),
        )
        .unwrap();
    assert_eq!(
        client
            .ingest_group_candidates(&group_snapshot(&OLD_ROSTER, 1), 1000)
            .unwrap()
            .linked,
        1
    );
    let draft = client.create_compose_draft(Some(conversation)).unwrap();
    let draft = client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "reply".into(),
                recipients: OLD_ROSTER.iter().map(|s| (*s).into()).collect(),
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    assert!(!client.compose_draft_is_new(draft.draft_id).unwrap());
    client
        .ingest_group_candidates(&group_snapshot(&NEW_ROSTER, 2), 1001)
        .unwrap();
    (fixture, conversation, draft)
}

#[test]
fn reply_draft_uses_roster_after_group_snapshot_changes() {
    let (fixture, conversation, draft) = stale_roster_draft();
    let client = &fixture.client;
    let new = NEW_ROSTER;
    client.publish_group_member_change_capability(true).unwrap();
    let request = crate::group_member_change::request_group_member_change(
        client,
        &crate::group_member_change::GroupMemberChangeInput {
            conversation_id: conversation.to_string(),
            action: "add".into(),
            member: "+14155552674".into(),
        },
    )
    .ok()
    .unwrap();
    assert!(request.accepted);
    assert!(request.reason.is_none());
    let request_id = request.request_id.unwrap();
    let projection = crate::group::conversation_group_view(client, conversation)
        .unwrap()
        .unwrap();
    assert!(projection.can_change_members);
    assert_eq!(projection.member_changes[0].request_id, request_id);
    assert_eq!(projection.member_changes[0].action, "add");
    assert_eq!(projection.member_changes[0].state, "sending");
    assert!(projection.member_change_settling);
    assert!(matches!(
        crate::group_member_change::dismiss_group_member_change(client, &request_id),
        Err(ComposeError::Core(_))
    ));
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute("UPDATE group_member_change_requests SET state='not_done', refusal='busy' WHERE request_id=?", [&request_id]).unwrap();
    crate::group_member_change::dismiss_group_member_change(client, &request_id)
        .ok()
        .unwrap();
    assert!(
        client
            .own_group_member_changes(conversation)
            .unwrap()
            .is_empty()
    );
    let removal = crate::group_member_change::request_group_member_change(
        client,
        &crate::group_member_change::GroupMemberChangeInput {
            conversation_id: conversation.to_string(),
            action: "remove".into(),
            member: new[2].into(),
        },
    )
    .ok()
    .unwrap();
    assert!(removal.accepted);
    let changes = crate::group::conversation_group_view(client, conversation)
        .unwrap()
        .unwrap()
        .member_changes;
    assert_eq!(changes[0].action, "remove");
    let mut limited = gateway(GatewayAvailability::Connected);
    limited.mms_max_recipients = Some(2);
    assert!(matches!(
        prepare_draft_send(
            client,
            &with_current_roster(client, conversation, input(&draft)),
            Some(&[limited])
        ),
        Err(ComposeError::Ui {
            code: "mms-too-many-recipients",
            ..
        })
    ));
    let prepared_input = prepared(prepare_draft_send(
        client,
        &with_current_roster(client, conversation, input(&draft)),
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    assert_eq!(prepared_input.recipient_ids, new);
    assert_eq!(prepared_input.id, draft.draft_id.to_string());
    assert_eq!(prepared_input.conversation_id, conversation.to_string());
    let stored = client.compose_draft(draft.draft_id).unwrap().unwrap();
    assert_eq!(stored.recipients, new);
    assert_eq!(
        prepared_input.expected_revision,
        stored.revision.to_string()
    );
    assert_eq!(stored.revision, draft.revision + 1);
    let roster = client.group_view(conversation).unwrap().unwrap();
    let messages_before = client.messages(conversation).unwrap().len();
    let mut stale = input(&stored);
    stale.expected_member_revision = Some("0".into());
    let refused = send_draft(
        client,
        &stale,
        Some(&[gateway(GatewayAvailability::Connected)]),
    )
    .ok()
    .unwrap();
    assert!(!refused.accepted);
    assert_eq!(refused.reason.as_deref(), Some("members_changed"));
    assert_eq!(refused.revision, Some(stored.revision.to_string()));
    assert_eq!(
        refused.group,
        Some(GroupRefusalView {
            members: new.iter().map(|s| (*s).to_owned()).collect(),
            member_revision: roster.member_revision.to_string(),
        })
    );
    assert_eq!(
        client.messages(conversation).unwrap().len(),
        messages_before
    );

    let members = (0..21)
        .map(|n| format!("+1415555{n:04}"))
        .collect::<Vec<_>>();
    let twenty = members[..20].iter().map(String::as_str).collect::<Vec<_>>();
    client
        .ingest_group_candidates(&group_snapshot(&twenty, 3), 1002)
        .unwrap();
    let updated = client.compose_draft(draft.draft_id).unwrap().unwrap();
    let at_limit = prepared(prepare_draft_send(
        client,
        &with_current_roster(client, conversation, input(&updated)),
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    assert_eq!(at_limit.recipient_ids.len(), 20);
    let twenty_one = members.iter().map(String::as_str).collect::<Vec<_>>();
    client
        .ingest_group_candidates(&group_snapshot(&twenty_one, 4), 1003)
        .unwrap();
    let updated = client.compose_draft(draft.draft_id).unwrap().unwrap();
    assert!(matches!(
        prepare_draft_send(
            client,
            &with_current_roster(client, conversation, input(&updated)),
            Some(&[gateway(GatewayAvailability::Connected)])
        ),
        Err(ComposeError::Ui {
            code: "invalid-recipient",
            ..
        })
    ));
    client
        .ingest_group_candidates(&group_snapshot(&new, 5), 1004)
        .unwrap();
    client
        .record_rcs_link_lifecycle(
            peppy_client_core::RcsCapabilityState::Linked,
            true,
            true,
            true,
            1004,
            1004,
        )
        .unwrap();
    client
        .record_rcs_link_lifecycle(
            peppy_client_core::RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1005,
            1005,
        )
        .unwrap();
    client
        .record_rcs_explicit_unlink_completed(1005, 1005)
        .unwrap();
    let stored = client.compose_draft(draft.draft_id).unwrap().unwrap();
    let mut limited = gateway(GatewayAvailability::Connected);
    limited.mms_max_recipients = Some(2);
    assert!(matches!(
        prepare_draft_send(
            client,
            &with_current_roster(client, conversation, input(&stored)),
            Some(&[limited])
        ),
        Err(ComposeError::Ui {
            code: "mms-too-many-recipients",
            ..
        })
    ));
}

#[test]
fn the_next_media_draft_keeps_rcs_after_an_mms_shaped_rcs_send() {
    let fixture = fixture();
    let source = fixture._directory.path().join("media.bin");
    std::fs::write(&source, b"media").unwrap();
    let attachment = fixture
        .client
        .prepare_attachment(&source, "image/jpeg", "photo.jpg")
        .unwrap();
    let conversation = ConversationId::new();
    let queued = fixture
        .client
        .queue_mms(
            peppy_client_core::OutgoingMms {
                conversation_id: conversation,
                recipients: vec!["+14155552671".into()],
                body: "caption".into(),
                attachment_ids: vec![attachment.attachment_id],
                subject: None,
            },
            parse_route(GATEWAY_ID, "sim").ok().unwrap(),
        )
        .unwrap();
    assert_eq!(
        conversation_context(&fixture.client, conversation)
            .ok()
            .unwrap()
            .1,
        Some(Transport::Mms)
    );
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute(
        "INSERT INTO rcs_media_send_status(message_id,attachment_index,state) VALUES(?,0,'sent')",
        [queued.message_id.to_string()],
    )
    .unwrap();
    assert_eq!(
        conversation_context(&fixture.client, conversation)
            .ok()
            .unwrap()
            .1,
        Some(Transport::Rcs)
    );
}

#[test]
fn a_first_rcs_group_media_send_keeps_one_album_and_its_create_fields() {
    let device: DeviceId = GATEWAY_ID.parse().unwrap();
    let fixture = fixture_for_device(device);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    fixture
        .client
        .publish_rcs_capability(
            &peppy_client_core::RcsLinkStatusEvent {
                gateway_device_id: device,
                state: peppy_client_core::RcsCapabilityState::Linked,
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
        )
        .unwrap();
    let mut ids = Vec::new();
    for (index, mime) in ["application/pdf", "video/mp4"].into_iter().enumerate() {
        let source = fixture._directory.path().join(format!("group-{index}"));
        std::fs::write(&source, vec![7_u8; 1024 * 1024]).unwrap();
        let attachment = fixture
            .client
            .prepare_attachment(&source, mime, "media")
            .unwrap();
        fixture
            .client
            .mark_attachment_uploaded(attachment.attachment_id, &uuid::Uuid::new_v4().to_string())
            .unwrap();
        ids.push(attachment.attachment_id);
    }
    let draft = fixture
        .client
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: Some("Media group".into()),
            text: "one caption".into(),
            recipients: vec!["+14155552671".into(), "+14155552672".into()],
            attachment_ids: ids,
            route: Some(parse_route(GATEWAY_ID, "sim").ok().unwrap()),
        })
        .unwrap();
    let mut request = input(&draft);
    request.group_name = Some("Media group".into());
    let result = send_draft(
        &fixture.client,
        &request,
        Some(&[gateway(GatewayAvailability::Connected)]),
    );
    assert!(
        result.is_ok(),
        "a capable RCS create route must not invoke the MMS split planner"
    );
    let messages = fixture.client.messages(draft.conversation_id).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload.record.attachments.len(), 2);
    assert_eq!(messages[0].payload.body, "one caption");
    assert_eq!(
        fixture
            .client
            .group_view(draft.conversation_id)
            .unwrap()
            .unwrap()
            .members
            .len(),
        2
    );
}

fn mark_synced(client: &Client, draft_id: DraftId) {
    let push = client
        .pending_draft_pushes()
        .unwrap()
        .into_iter()
        .find(|push| push.draft_id == draft_id)
        .unwrap();
    client
        .record_draft_push(
            draft_id,
            push.revision_id,
            DraftPushOutcome::Accepted {
                branch_id: uuid::Uuid::new_v4(),
                expires_at_ms: 1_000,
                conflict: false,
            },
        )
        .unwrap();
}

fn prepared(result: Result<PreparedDraftSend, ComposeError>) -> DraftInput {
    match result {
        Ok(PreparedDraftSend::Ready(input)) => input,
        Ok(PreparedDraftSend::Refused(_)) => panic!("draft preflight was refused"),
        Err(ComposeError::Ui { code, .. }) => panic!("draft preflight should succeed: {code}"),
        Err(_) => panic!("draft preflight should succeed with a core error"),
    }
}

fn gateway(availability: GatewayAvailability) -> GatewayView {
    GatewayView {
        id: GATEWAY_ID.into(),
        name: "Gateway".into(),
        sim_id: "sim".into(),
        online: false,
        simulated: false,
        supports_sms: true,
        supports_mms: true,
        availability,
        setting_up: availability == GatewayAvailability::SettingUp,
        last_seen_age_seconds: None,
        presence: None,
        wake_route: false,
        capability_note: None,
        mms_content_version: Some(2),
        mms_max_bytes: None,
        mms_limit_source: None,
        mms_max_recipients: None,
    }
}

#[test]
fn setting_up_flag_refuses_send_even_when_presentation_is_delayed() {
    let mut delayed = gateway(GatewayAvailability::Delayed);
    delayed.setting_up = true;
    match gateway_sendable(&delayed) {
        Err(ComposeError::Ui { code, .. }) => assert_eq!(code, "gateway-setting-up"),
        _ => panic!("a setting-up phone must not be sendable while its presence is delayed"),
    }
}

#[test]
fn setting_up_route_is_refused_by_route_lookup_and_send_guard() {
    let mut placeholder = gateway(GatewayAvailability::SettingUp);
    placeholder.sim_id = String::new();
    assert!(find_route(std::slice::from_ref(&placeholder), GATEWAY_ID, "").is_none());

    let routed = gateway(GatewayAvailability::SettingUp);
    let found = find_route(std::slice::from_ref(&routed), GATEWAY_ID, "sim")
        .expect("the reported route is found");
    match gateway_sendable(found) {
        Err(ComposeError::Ui { code, .. }) => assert_eq!(code, "gateway-setting-up"),
        _ => panic!("a setting-up phone must not be sendable"),
    }
}

#[test]
fn send_guard_blocks_unavailable_states_and_keeps_unknown_sendable() {
    for availability in [
        GatewayAvailability::Offline,
        GatewayAvailability::NeverConnected,
        GatewayAvailability::SettingUp,
        GatewayAvailability::NoSmsSim,
        GatewayAvailability::SmsPermissionNeeded,
        GatewayAvailability::SmsUnavailable,
        GatewayAvailability::CapabilitiesUnknown,
        GatewayAvailability::UnsupportedPlatform,
    ] {
        assert!(
            gateway_sendable(&gateway(availability)).is_err(),
            "{availability:?}"
        );
    }
    for availability in [
        GatewayAvailability::Unknown,
        GatewayAvailability::Connected,
        GatewayAvailability::Delayed,
    ] {
        assert!(
            gateway_sendable(&gateway(availability)).is_ok(),
            "{availability:?}"
        );
    }
}

#[test]
fn prepare_rejects_invalid_source_route_and_mms_limits_before_send_intent() {
    let fixture = fixture();
    let draft = saved_draft(&fixture.client, vec!["+14155552671", "+14155552672"]);
    let draft_input = input(&draft);
    let gateways = [gateway(GatewayAvailability::Connected)];

    let mut foreign = input(&draft);
    foreign.conversation_id = ConversationId::new().to_string();
    assert!(prepare_draft_send(&fixture.client, &foreign, Some(&gateways)).is_err());

    let mut unavailable = input(&draft);
    unavailable.gateway_id = Some("other".into());
    assert!(prepare_draft_send(&fixture.client, &unavailable, Some(&gateways)).is_err());

    let mut no_mms = gateway(GatewayAvailability::Connected);
    no_mms.supports_mms = false;
    assert!(prepare_draft_send(&fixture.client, &draft_input, Some(&[no_mms])).is_err());

    let mut too_small = gateway(GatewayAvailability::Connected);
    too_small.mms_max_bytes = Some(1);
    assert!(prepare_draft_send(&fixture.client, &draft_input, Some(&[too_small])).is_err());
    assert_eq!(
        fixture
            .client
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .revision,
        draft.revision
    );
}

#[test]
fn prepare_canonicalizes_before_the_sync_send_gate() {
    let fixture = fixture();
    let captured = fixture
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("compose-context".into()),
            imported: false,
        })
        .unwrap();
    let saved = match save_draft(
        &fixture.client,
        &DraftInput {
            id: String::new(),
            conversation_id: captured.conversation_id.to_string(),
            text: "reply".into(),
            recipient_ids: vec![],
            attachment_ids: vec![],
            gateway_id: None,
            sim_id: None,
            expected_revision: "0".into(),
            group_name: None,
            expected_member_revision: None,
            group_create_confirm_duplicate: None,
            reply_to: None,
        },
    ) {
        Ok(saved) => saved,
        Err(_) => panic!("draft save should succeed"),
    };
    let draft = fixture
        .client
        .compose_draft(saved.id.parse().unwrap())
        .unwrap()
        .unwrap();
    mark_synced(&fixture.client, draft.draft_id);

    let prepared = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    let stored = fixture
        .client
        .compose_draft(draft.draft_id)
        .unwrap()
        .unwrap();
    assert_eq!(prepared.expected_revision, stored.revision.to_string());
    assert_eq!(prepared.recipient_ids, ["+14155552671"]);
    assert!(matches!(
        stored.route.as_ref(),
        Some(GatewayRoute::Carrier { subscription_id, .. }) if subscription_id == "sim"
    ));
    assert_eq!(
        fixture
            .client
            .begin_draft_send(draft.draft_id, stored.revision, None),
        Err(CoreError::DraftNotSynced)
    );
}

#[test]
fn accepted_send_uses_the_durable_intent_instead_of_mutable_draft_input() {
    let fixture = fixture();
    let draft = saved_draft(&fixture.client, vec!["+14155552671"]);
    let prepared = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    let prepared_id = DraftId::from_str(&prepared.id).unwrap();
    let prepared_revision = prepared.expected_revision.parse().unwrap();
    mark_synced(&fixture.client, prepared_id);
    let command = fixture
        .client
        .begin_draft_send(
            prepared_id,
            prepared.expected_revision.parse().unwrap(),
            match prepared_draft_send_parts(
                &fixture.client,
                &prepared,
                Some(&[gateway(GatewayAvailability::Connected)]),
            ) {
                Ok(parts) => parts,
                Err(_) => panic!("prepared send should have a valid plan"),
            },
        )
        .unwrap()
        .remote
        .unwrap()
        .command_id;

    let mut changed = prepared;
    changed.text = "changed after approval".into();
    let accepted = match send_draft_accepted(&fixture.client, &changed, command) {
        Ok(accepted) => accepted,
        Err(_) => panic!("accepted send should queue the sealed command"),
    };
    assert!(accepted.accepted);
    assert_eq!(
        fixture
            .client
            .begin_draft_send(prepared_id, prepared_revision, None)
            .unwrap()
            .remote
            .unwrap()
            .command_id,
        command
    );
}

#[test]
fn accepted_group_send_carries_the_group_fields_from_its_intent() {
    let fixture = fixture();
    let draft = saved_draft(&fixture.client, vec!["+14155552671", "+14155552672"]);
    let mut named = input(&draft);
    named.group_name = Some("Weekend".into());
    let saved = match save_draft(&fixture.client, &named) {
        Ok(view) => view,
        Err(_) => panic!("a named group draft should save"),
    };
    assert_eq!(saved.group_name.as_deref(), Some("Weekend"));

    let current = fixture
        .client
        .compose_draft(DraftId::from_str(&saved.id).unwrap())
        .unwrap()
        .unwrap();
    let prepared = prepared(prepare_draft_send(
        &fixture.client,
        &input(&current),
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    let draft_id = DraftId::from_str(&prepared.id).unwrap();
    mark_synced(&fixture.client, draft_id);
    let group = GroupDraftSend {
        group_name: Some("Weekend".into()),
        expected_member_revision: None,
        group_create_confirm_duplicate: false,
    };
    let command = fixture
        .client
        .begin_draft_send_for_group(
            draft_id,
            prepared.expected_revision.parse().unwrap(),
            None,
            Some(group),
        )
        .unwrap()
        .remote
        .unwrap()
        .command_id;

    send_draft_accepted(&fixture.client, &prepared, command)
        .unwrap_or_else(|_| panic!("the accepted group send should queue"));
    // A group send writes the roster with the intent's name; a 1:1 send would write none.
    let view = fixture
        .client
        .group_view(ConversationId::from_str(&prepared.conversation_id).unwrap())
        .unwrap()
        .expect("the accepted group send writes its roster");
    assert_eq!(view.name.as_deref(), Some("Weekend"));
    assert_eq!(view.members.len(), 2);
}

#[test]
fn group_name_is_kept_only_for_a_group_and_capped() {
    let kept = |name: &str, recipients| {
        draft_group_name(&Some(name.into()), recipients)
            .ok()
            .flatten()
    };
    assert_eq!(kept("Weekend", 2).as_deref(), Some("Weekend"));
    assert_eq!(kept("Weekend", 1), None);
    assert_eq!(kept("  ", 3), None);
    let long = "x".repeat(GROUP_NAME_MAX_CHARS + 1);
    assert!(draft_group_name(&Some(long), 2).is_err());
}

#[test]
fn accepted_send_is_idempotent_after_the_command_is_already_queued() {
    let fixture = fixture();
    let draft = saved_draft(&fixture.client, vec!["+14155552671"]);
    let prepared = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    let draft_id = DraftId::from_str(&prepared.id).unwrap();
    mark_synced(&fixture.client, draft_id);
    let command = fixture
        .client
        .begin_draft_send(draft_id, prepared.expected_revision.parse().unwrap(), None)
        .unwrap()
        .remote
        .unwrap()
        .command_id;

    assert!(send_draft_accepted(&fixture.client, &prepared, command).is_ok());

    assert!(send_draft_accepted(&fixture.client, &prepared, command).is_ok());
}

#[test]
fn accepted_split_send_reports_persisted_parts_after_terminal_recovery() {
    let fixture = fixture();
    let attachment_ids: Vec<AttachmentId> = (0..6)
        .map(|index| {
            let source = fixture._directory.path().join(format!("image-{index}.jpg"));
            std::fs::write(&source, vec![0; 100_000]).unwrap();
            fixture
                .client
                .prepare_attachment(&source, "image/jpeg", "image.jpg")
                .unwrap()
                .attachment_id
        })
        .collect();
    let draft = saved_draft(&fixture.client, vec!["+14155552671"]);
    let draft = fixture
        .client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "caption".into(),
                recipients: draft.recipients,
                attachment_ids: attachment_ids.clone(),
                route: None,
            },
        )
        .unwrap();
    for attachment_id in attachment_ids {
        fixture
            .client
            .mark_attachment_uploaded(attachment_id, &uuid::Uuid::new_v4().to_string())
            .unwrap();
    }
    let mut planned_gateway = gateway(GatewayAvailability::Connected);
    planned_gateway.mms_content_version = Some(4);
    let prepared = prepared(prepare_draft_send(
        &fixture.client,
        &input(&draft),
        Some(&[planned_gateway.clone()]),
    ));
    let draft_id = DraftId::from_str(&prepared.id).unwrap();
    mark_synced(&fixture.client, draft_id);
    let command = fixture
        .client
        .begin_draft_send(
            draft_id,
            prepared.expected_revision.parse().unwrap(),
            match prepared_draft_send_parts(&fixture.client, &prepared, Some(&[planned_gateway])) {
                Ok(parts) => parts,
                Err(_) => panic!("prepared split send should have a valid plan"),
            },
        )
        .unwrap()
        .remote
        .unwrap()
        .command_id;

    fixture
        .client
        .apply_draft_changes(
            vec![RemoteDraftChange::Terminal {
                draft_id,
                reason: DraftTerminalReasonCore::Sent,
                command_id: Some(command),
            }],
            "1",
        )
        .unwrap();

    let first = match send_draft_accepted(&fixture.client, &prepared, command) {
        Ok(result) => result,
        Err(_) => panic!("terminal-first accepted send should report its durable part count"),
    };
    let repeated = match send_draft_accepted(&fixture.client, &prepared, command) {
        Ok(result) => result,
        Err(_) => panic!("repeated accepted send should report its durable part count"),
    };
    assert_eq!(first.parts, Some(3));
    assert_eq!(repeated.parts, Some(3));
}

#[test]
fn sms_send_does_not_run_the_mms_split_planner() {
    let fixture = fixture();
    let mut draft = saved_draft(&fixture.client, vec!["+14155552671"]);
    draft = fixture
        .client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "body".into(),
                recipients: draft.recipients.clone(),
                attachment_ids: vec![],
                route: draft.route.clone(),
            },
        )
        .unwrap();
    let mut constrained_gateway = gateway(GatewayAvailability::Connected);
    constrained_gateway.mms_content_version = Some(3);
    constrained_gateway.mms_max_bytes = Some(2);

    assert!(
        send_draft(
            &fixture.client,
            &input(&draft),
            Some(&[constrained_gateway])
        )
        .is_ok()
    );
}

fn group_input(expected_member_revision: Option<&str>) -> DraftInput {
    DraftInput {
        id: DraftId::new().to_string(),
        conversation_id: String::new(),
        text: "hi".into(),
        recipient_ids: vec!["+15551230001".into(), "+15551230002".into()],
        attachment_ids: vec![],
        gateway_id: None,
        sim_id: None,
        expected_revision: "1".into(),
        group_name: Some("Weekend".into()),
        expected_member_revision: expected_member_revision.map(str::to_owned),
        group_create_confirm_duplicate: Some(true),
        reply_to: None,
    }
}

#[test]
fn group_send_fields_carry_the_composer_expectation() {
    let fields = group_send(&group_input(Some("42")))
        .ok()
        .expect("valid fields");

    assert_eq!(
        fields,
        GroupDraftSend {
            group_name: Some("Weekend".into()),
            expected_member_revision: Some(42),
            group_create_confirm_duplicate: true,
        }
    );
    assert_eq!(
        group_send(&group_input(None))
            .ok()
            .expect("valid fields")
            .expected_member_revision,
        None
    );
}

#[test]
fn group_send_rejects_a_malformed_member_revision() {
    assert!(group_send(&group_input(Some("4x"))).is_err());
    assert!(group_send(&group_input(Some("-1"))).is_err());
}

#[test]
fn members_changed_refusal_keeps_the_draft_revision_and_reason() {
    let refused = members_changed_refusal(7, None);

    assert!(!refused.accepted);
    assert_eq!(refused.status, "failed-before-submit");
    assert_eq!(refused.reason.as_deref(), Some("members_changed"));
    assert_eq!(refused.revision.as_deref(), Some("7"));
    assert!(refused.group.is_none());
}

fn linked_reply_clients(
    direction: Direction,
) -> (tempfile::TempDir, Client, Client, ConversationId) {
    use peppy_client_core::{
        GroupLinkState, RcsCapabilityState, RcsGroupSender, RcsLinkStatusEvent,
        RcsObservationProvenance, RcsProjectedRecord, RcsReceiveOutcome,
    };
    use serde_json::json;

    let directory = tempfile::tempdir().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key(PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let open = |name, device_id| {
        let client = Client::open(
            ClientConfig {
                database_path: directory.path().join(name),
                vault_id,
                device_id,
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        client.set_server_compaction_state(true, true).unwrap();
        client.unlock(&profile, &header, PASSPHRASE).unwrap();
        client
    };
    let device = GATEWAY_ID.parse().unwrap();
    let phone = open("gateway.db", device);
    let desktop = open("desktop.db", DeviceId::new());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    phone
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: device,
                state: RcsCapabilityState::Linked,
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
        )
        .unwrap();
    phone
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    linked_reply_gateway_database(&directory)
            .execute(
                "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                [json!({"link_generation": 1, "session_generation": 1, "context_revision": 1, "link_state": 0}).to_string()],
            )
            .unwrap();
    let participants = ["+14155550100", "+14155552671", "+14155552672"]
        .into_iter()
        .enumerate()
        .map(|(index, number)| {
            json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number,
                "participant_id_present": true, "number_present": true,
                "visible": true, "self": index == 0, "canonical_address": number,
                "canonical_address_present": true, "display_name": "",
            })
        })
        .collect::<Vec<_>>();
    let snapshot = json!({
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
    phone
        .ingest_group_candidates(&snapshot.to_string(), now)
        .unwrap();
    let context = phone.rcs_receive_context("g-weekend").unwrap().unwrap();
    let (sender, expected_ingest, sender_address) = match direction {
        Direction::Incoming => (
            RcsGroupSender::Address("+14155552671".into()),
            RcsReceiveOutcome::Inserted,
            Some("+14155552671"),
        ),
        Direction::Outgoing => (
            RcsGroupSender::SelfSent,
            RcsReceiveOutcome::UnmatchedOutgoing,
            None,
        ),
    };
    assert_eq!(
        phone
            .ingest_rcs_receive_observation(
                context.conversation_id,
                context.ownership_generation,
                RcsProjectedRecord {
                    google_message_id: "link-message".into(),
                    google_conversation_id: "g-weekend".into(),
                    direction,
                    body: "link history".into(),
                    sent_at_ms: Some(now),
                    tmp_id: None,
                    rcs_reported: true,
                    e2ee_reported: None,
                    alternate_message_ids: Vec::new(),
                    attachments: Vec::new(),
                },
                Some(sender),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        expected_ingest,
    );
    replay_linked_reply_outbox(&phone, &desktop);
    let view = desktop
        .group_view(context.conversation_id)
        .unwrap()
        .unwrap();
    assert_eq!(view.state, GroupLinkState::Live);
    assert_eq!(view.members, ["+14155552671", "+14155552672"]);
    assert!(view.member_revision > 0);
    let latest = desktop
        .latest_message(context.conversation_id)
        .unwrap()
        .unwrap();
    assert_eq!(latest.payload.direction, direction);
    assert_eq!(latest.payload.transport, Transport::Rcs);
    assert!(latest.payload.recipients.is_empty());
    assert_eq!(latest.payload.sender_address.as_deref(), sender_address);
    assert!(matches!(
        desktop.mms_reply_context(context.conversation_id),
        Err(CoreError::NotFound)
    ));
    (directory, desktop, phone, context.conversation_id)
}

fn linked_reply_gateway_database(directory: &tempfile::TempDir) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(directory.path().join("gateway.db")).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

fn replay_linked_reply_outbox(sender: &Client, receiver: &Client) {
    use peppy_client_core::Cursor;

    let mut cursor = receiver.receive_cursor().unwrap().0;
    for envelope in sender.pending_outbox().unwrap() {
        cursor += 1;
        receiver.ingest(&envelope, Cursor(cursor)).unwrap();
    }
    receiver.observe_replay_head(Cursor(cursor)).unwrap();
    receiver.apply_pending(100).unwrap();
}

fn linked_reply_draft(client: &Client, conversation: ConversationId) -> DraftInput {
    let draft = client.create_compose_draft(Some(conversation)).unwrap();
    let draft = client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: "reply".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let mut request = input(&draft);
    request.expected_member_revision = Some(
        client
            .group_view(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    request
}

#[test]
fn linked_reply_wrong_gateway_is_refused_before_save() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let mut request = linked_reply_draft(&desktop, conversation);
    let original_revision = request.expected_revision.clone();
    let mut wrong = gateway(GatewayAvailability::Connected);
    wrong.id = DeviceId::new().to_string();
    request.gateway_id = Some(wrong.id.clone());
    let owner = gateway(GatewayAvailability::Connected);
    match prepare_draft_send(&desktop, &request, Some(&[wrong, owner])) {
        Err(ComposeError::Ui { code, message }) => {
            assert_eq!(code, "group-route-not-owner");
            assert_eq!(message, "choose Gateway to message this group.");
        }
        _ => panic!("expected owner refusal"),
    }
    let mut wrong = gateway(GatewayAvailability::Connected);
    wrong.id = request.gateway_id.clone().unwrap();
    match prepare_draft_send(&desktop, &request, Some(&[wrong])) {
        Err(ComposeError::Ui { code, message }) => {
            assert_eq!(code, "group-route-not-owner");
            assert_eq!(message, "the phone linked to this group isn't available.");
        }
        _ => panic!("expected owner refusal without a reported owner"),
    }
    let mut wrong = gateway(GatewayAvailability::Connected);
    wrong.id = request.gateway_id.clone().unwrap();
    let mut owner = gateway(GatewayAvailability::Connected);
    owner.name = "  \t".to_owned();
    match prepare_draft_send(&desktop, &request, Some(&[wrong, owner])) {
        Err(ComposeError::Ui { code, message }) => {
            assert_eq!(code, "group-route-not-owner");
            assert_eq!(message, "the phone linked to this group isn't available.");
        }
        _ => panic!("expected owner refusal with a blank owner name"),
    }
    assert_eq!(
        desktop
            .compose_draft(request.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .revision
            .to_string(),
        original_revision
    );
    replay_linked_reply_outbox(&desktop, &phone);
    assert!(phone.pending_automatic_commands().unwrap().is_empty());
}

#[test]
fn stale_member_revision_refuses_before_saving_reply() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let mut request = linked_reply_draft(&desktop, conversation);
    request.expected_member_revision = Some("0".into());
    let gateways = [gateway(GatewayAvailability::Connected)];
    let refusal = match prepare_draft_send(&desktop, &request, Some(&gateways)) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected stale members refusal"),
    };
    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    assert_eq!(
        refusal.revision.as_deref(),
        Some(request.expected_revision.as_str())
    );
    assert_eq!(
        desktop
            .compose_draft(request.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .revision
            .to_string(),
        request.expected_revision
    );
    let group = refusal.group.unwrap();
    let draft = desktop
        .compose_draft(request.id.parse().unwrap())
        .unwrap()
        .unwrap();
    let reviewed = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: group.members,
                ..Default::default()
            },
        )
        .unwrap();
    let mut reviewed_request = input(&reviewed);
    reviewed_request.expected_member_revision = Some(group.member_revision);
    assert!(
        matches!(send_draft(&desktop, &reviewed_request, Some(&gateways)), Ok(result) if result.accepted)
    );
    replay_linked_reply_outbox(&desktop, &phone);
    assert_eq!(phone.pending_automatic_commands().unwrap().len(), 1);
}

#[test]
fn linked_reply_accepts_national_recipients_and_own_number() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    phone.set_mms_own_address("sim", "+14155550100").unwrap();
    replay_linked_reply_outbox(&phone, &desktop);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(request.id.parse().unwrap())
        .unwrap()
        .unwrap();
    let recipients = vec![
        "4155552671".into(),
        "4155552672".into(),
        "+14155550100".into(),
    ];
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: recipients.clone(),
                ..Default::default()
            },
        )
        .unwrap();
    let mut request = input(&draft);
    request.expected_member_revision = Some(
        desktop
            .linked_group(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    let gateways = [gateway(GatewayAvailability::Connected)];
    let prepared = prepared(prepare_draft_send(&desktop, &request, Some(&gateways)));
    assert_eq!(prepared.recipient_ids, ["+14155552671", "+14155552672"]);
    assert_eq!(prepared.conversation_id, conversation.to_string());
    assert!(
        matches!(queue_prepared_draft_send(&desktop, &prepared, Some(&gateways)), Ok(sent) if sent.accepted)
    );
    replay_linked_reply_outbox(&desktop, &phone);
    assert_eq!(
        phone.pending_automatic_commands().unwrap()[0]
            .message
            .recipients,
        prepared.recipient_ids
    );
}

#[test]
fn linked_reply_own_number_only_is_members_changed() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    phone.set_mms_own_address("sim", "+14155550100").unwrap();
    replay_linked_reply_outbox(&phone, &desktop);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(request.id.parse().unwrap())
        .unwrap()
        .unwrap();
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: vec!["+14155550100".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let result = prepare_draft_send(
        &desktop,
        &input(&draft),
        Some(&[gateway(GatewayAvailability::Connected)]),
    );
    assert!(
        matches!(result, Ok(PreparedDraftSend::Refused(view)) if view.reason.as_deref() == Some("members_changed"))
    );
}

#[test]
fn linked_new_draft_with_own_number_stays_in_group() {
    let (directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    phone.set_mms_own_address("sim", "+14155550100").unwrap();
    replay_linked_reply_outbox(&phone, &desktop);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(request.id.parse().unwrap())
        .unwrap()
        .unwrap();
    let recipients = vec![
        "+14155552671".into(),
        "+14155552672".into(),
        "+14155550100".into(),
    ];
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: recipients.clone(),
                ..Default::default()
            },
        )
        .unwrap();
    let db = rusqlite::Connection::open(directory.path().join("desktop.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute(
        "UPDATE compose_drafts SET draft_only=1 WHERE draft_id=?",
        [draft.draft_id.to_string()],
    )
    .unwrap();
    let mut request = input(&draft);
    request.expected_member_revision = Some(
        desktop
            .linked_group(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    let gateways = [gateway(GatewayAvailability::Connected)];
    let prepared = prepared(prepare_draft_send(&desktop, &request, Some(&gateways)));
    assert_eq!(prepared.conversation_id, conversation.to_string());
    assert_eq!(prepared.recipient_ids, recipients);
    assert!(
        matches!(queue_prepared_draft_send(&desktop, &prepared, Some(&gateways)), Ok(sent) if sent.accepted)
    );
    replay_linked_reply_outbox(&desktop, &phone);
    assert_eq!(
        phone.pending_automatic_commands().unwrap()[0]
            .message
            .record
            .conversation_id,
        conversation
    );
}

#[test]
fn proving_group_with_mms_history_does_not_plan_split() {
    let (directory, _desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    linked_reply_gateway_database(&directory)
        .execute(
            "UPDATE rcs_group_mapping SET state='proving' WHERE conversation_id=?",
            [conversation.to_string()],
        )
        .unwrap();
    phone
        .capture_incoming_mms(peppy_client_core::IncomingMms {
            conversation_id: Some(conversation),
            sender_address: "+14155552671".into(),
            body: "MMS".into(),
            provider_message_id: Some("proving-mms".into()),
            imported: false,
            attachment_ids: vec![],
            recipients: vec!["+14155552672".into()],
            subject: None,
        })
        .unwrap();
    let mut request = linked_reply_draft(&phone, conversation);
    request.attachment_ids = vec![AttachmentId::new().to_string()];
    assert!(matches!(
        prepared_draft_send_parts(
            &phone,
            &request,
            Some(&[gateway(GatewayAvailability::Connected)])
        ),
        Ok(None)
    ));
}

#[test]
fn group_reply_after_link_message_uses_the_roster() {
    let (directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let prepared = prepared(prepare_draft_send(&desktop, &request, Some(&gateways)));
    let result = queue_prepared_draft_send(&desktop, &prepared, Some(&gateways));
    assert!(matches!(result, Ok(sent) if sent.accepted));
    replay_linked_reply_outbox(&desktop, &phone);
    let commands = phone.pending_automatic_commands().unwrap();
    assert_eq!(commands.len(), 1);
    let command = &commands[0];
    assert_eq!(command.message.record.conversation_id, conversation);
    let fields = linked_reply_gateway_database(&directory).query_row(
        "SELECT v FROM metadata WHERE k=?",
        [format!("rcs_group_send_v1/{}", command.command_id)],
        |row| row.get::<_, String>(0),
    );
    let fields: serde_json::Value = match fields {
        Ok(value) => serde_json::from_str(&value).unwrap(),
        Err(rusqlite::Error::QueryReturnedNoRows) => serde_json::Value::Null,
        Err(error) => panic!("group fields query failed: {error}"),
    };
    assert!(
        fields
            .get("group_create")
            .is_none_or(serde_json::Value::is_null)
    );
    let carrier_decision = phone.begin_send_attempt(command.command_id).unwrap();
    assert_eq!(
        carrier_decision,
        peppy_client_core::PermitDecision::Blocked(
            peppy_client_core::PermitBlock::CarrierOnlyProofUnavailable
        )
    );
    assert_eq!(
        (
            command.message.recipients.as_slice(),
            command.message.transport,
            fields
                .get("expected_member_revision")
                .and_then(serde_json::Value::as_u64)
        ),
        (
            &["+14155552671".to_owned(), "+14155552672".to_owned()][..],
            Transport::Mms,
            request
                .expected_member_revision
                .as_deref()
                .map(|value| value.parse().unwrap())
        ),
        "group reply fields: {fields}; carrier admission: {carrier_decision:?}",
    );
}

#[test]
fn group_reply_after_own_link_message_uses_the_roster() {
    let (directory, desktop, phone, conversation) = linked_reply_clients(Direction::Outgoing);
    let request = linked_reply_draft(&desktop, conversation);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let prepared = prepared(prepare_draft_send(&desktop, &request, Some(&gateways)));
    assert_eq!(prepared.recipient_ids, ["+14155552671", "+14155552672"]);
    let result = queue_prepared_draft_send(&desktop, &prepared, Some(&gateways));
    assert!(matches!(result, Ok(sent) if sent.accepted));
    replay_linked_reply_outbox(&desktop, &phone);
    let commands = phone.pending_automatic_commands().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].message.recipients, prepared.recipient_ids);
    assert_eq!(commands[0].message.transport, Transport::Mms);
    let fields: String = linked_reply_gateway_database(&directory)
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("rcs_group_send_v1/{}", commands[0].command_id)],
            |row| row.get(0),
        )
        .unwrap();
    let fields: serde_json::Value = serde_json::from_str(&fields).unwrap();
    assert!(
        fields
            .get("group_create")
            .is_none_or(serde_json::Value::is_null)
    );
    assert_eq!(
        fields["expected_member_revision"].as_u64(),
        request
            .expected_member_revision
            .as_deref()
            .map(|value| value.parse().unwrap())
    );
}

#[test]
fn group_reply_after_link_message_without_revision_is_reviewed_not_sent() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let mut request = linked_reply_draft(&desktop, conversation);
    request.expected_member_revision = None;
    let gateways = [gateway(GatewayAvailability::Connected)];
    let draft_id: DraftId = request.id.parse().unwrap();
    let before = desktop.compose_draft(draft_id).unwrap().unwrap();
    let group = desktop.linked_group(conversation).unwrap().unwrap();
    // Without a proved revision the host refuses before saving or creating a send intent.
    let refusal = match prepare_draft_send(&desktop, &request, Some(&gateways)) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected members-changed refusal"),
    };
    assert!(!refusal.accepted);
    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    assert_eq!(
        refusal.revision.as_deref(),
        Some(request.expected_revision.as_str())
    );
    let view = refusal.group.expect("the current roster");
    assert_eq!(view.members, group.members);
    assert_eq!(view.member_revision, group.member_revision.to_string());
    let after = desktop.compose_draft(draft_id).unwrap().unwrap();
    assert_eq!(after.revision, before.revision);
    assert!(after.recipients.is_empty());
    replay_linked_reply_outbox(&desktop, &phone);
    assert!(phone.pending_automatic_commands().unwrap().is_empty());
}

#[test]
fn linked_new_compose_with_subset_is_invalid() {
    let (directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(DraftId::from_str(&request.id).unwrap())
        .unwrap()
        .unwrap();
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: vec!["+14155552671".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let db = rusqlite::Connection::open(directory.path().join("desktop.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute(
        "UPDATE compose_drafts SET draft_only=1 WHERE draft_id=?",
        [draft.draft_id.to_string()],
    )
    .unwrap();
    assert!(desktop.compose_draft_is_new(draft.draft_id).unwrap());
    let mut request = input(&draft);
    request.expected_member_revision = Some(
        desktop
            .linked_group(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    let gateways = [gateway(GatewayAvailability::Connected)];
    assert!(matches!(
        send_draft(&desktop, &request, Some(&gateways)),
        Err(ComposeError::Ui {
            code: "invalid-recipient",
            ..
        })
    ));
    assert_eq!(
        desktop
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .revision,
        draft.revision
    );
    replay_linked_reply_outbox(&desktop, &phone);
    assert!(phone.pending_automatic_commands().unwrap().is_empty());
}

#[test]
fn reviewed_prepare_refuses_a_stale_reply_and_accepts_an_implicit_reply() {
    let (_directory, desktop, _phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(DraftId::from_str(&request.id).unwrap())
        .unwrap()
        .unwrap();
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: vec!["+14155552671".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let request = input(&draft);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let refusal = match prepare_draft_send(&desktop, &request, Some(&gateways)) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected members-changed refusal"),
    };
    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    assert_eq!(
        refusal.revision.as_deref(),
        Some(request.expected_revision.as_str())
    );
    assert_eq!(
        refusal.group.unwrap().members,
        ["+14155552671", "+14155552672"]
    );
    assert_eq!(
        desktop
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .revision,
        draft.revision
    );
    let reviewed = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: vec![],
                ..Default::default()
            },
        )
        .unwrap();
    let mut reviewed_input = input(&reviewed);
    reviewed_input.expected_member_revision = Some(
        desktop
            .linked_group(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    let ready = prepared(prepare_draft_send(
        &desktop,
        &reviewed_input,
        Some(&gateways),
    ));
    assert_eq!(ready.recipient_ids, ["+14155552671", "+14155552672"]);
}

#[test]
fn linked_reply_subset_with_stale_revision_is_refused_and_reviewed_resend_succeeds() {
    let (directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(DraftId::from_str(&request.id).unwrap())
        .unwrap()
        .unwrap();
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: vec!["+14155552671".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let mut request = input(&draft);
    request.expected_member_revision = Some("0".into());
    let gateways = [gateway(GatewayAvailability::Connected)];
    let refusal = send_draft(&desktop, &request, Some(&gateways))
        .unwrap_or_else(|_| panic!("expected members-changed result"));
    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    assert!(!refusal.accepted);
    let current = desktop.compose_draft(draft.draft_id).unwrap().unwrap();
    assert_eq!(current.revision, draft.revision);
    replay_linked_reply_outbox(&desktop, &phone);
    assert!(phone.pending_automatic_commands().unwrap().is_empty());
    let reviewed = desktop
        .save_compose_draft(
            current.draft_id,
            current.revision,
            ComposeDraftUpdate {
                text: current.text,
                recipients: desktop.linked_group(conversation).unwrap().unwrap().members,
                ..Default::default()
            },
        )
        .unwrap();
    request = input(&reviewed);
    request.expected_member_revision = Some(
        desktop
            .linked_group(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    assert!(matches!(send_draft(&desktop, &request, Some(&gateways)), Ok(sent) if sent.accepted));
    replay_linked_reply_outbox(&desktop, &phone);
    let commands = phone.pending_automatic_commands().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].message.transport, Transport::Mms);
    assert_eq!(commands[0].message.recipients, reviewed.recipients);
    let fields: String = linked_reply_gateway_database(&directory)
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("rcs_group_send_v1/{}", commands[0].command_id)],
            |row| row.get(0),
        )
        .unwrap();
    let fields: serde_json::Value = serde_json::from_str(&fields).unwrap();
    assert!(
        fields
            .get("group_create")
            .is_none_or(serde_json::Value::is_null)
    );
    assert_eq!(
        fields["expected_member_revision"].as_u64(),
        request
            .expected_member_revision
            .as_deref()
            .map(|value| value.parse().unwrap())
    );
}

#[test]
fn linked_reply_subset_with_current_revision_sends_to_roster() {
    let (directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let draft = desktop
        .compose_draft(request.id.parse().unwrap())
        .unwrap()
        .unwrap();
    let draft = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: draft.text,
                recipients: vec!["+14155552671".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let group = desktop.linked_group(conversation).unwrap().unwrap();
    let mut request = input(&draft);
    request.expected_member_revision = Some(group.member_revision.to_string());
    let gateways = [gateway(GatewayAvailability::Connected)];
    assert!(matches!(send_draft(&desktop, &request, Some(&gateways)), Ok(sent) if sent.accepted));
    replay_linked_reply_outbox(&desktop, &phone);
    let commands = phone.pending_automatic_commands().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].message.recipients, group.members);
    let fields: String = linked_reply_gateway_database(&directory)
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("rcs_group_send_v1/{}", commands[0].command_id)],
            |row| row.get(0),
        )
        .unwrap();
    let fields: serde_json::Value = serde_json::from_str(&fields).unwrap();
    assert_eq!(
        fields["expected_member_revision"].as_u64(),
        Some(group.member_revision)
    );
    assert!(
        fields
            .get("group_create")
            .is_none_or(serde_json::Value::is_null)
    );
}

#[test]
fn stale_link_group_revision_is_refused_before_queueing() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let prepared = prepared(prepare_draft_send(&desktop, &request, Some(&gateways)));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let participants = ["+14155550100", "+14155552672", "+14155552673"]
        .into_iter()
        .enumerate()
        .map(|(index, number)| {
            serde_json::json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number, "participant_id_present": true,
                "number_present": true, "visible": true, "self": index == 0,
                "canonical_address": number, "canonical_address_present": true, "display_name": ""
            })
        })
        .collect::<Vec<_>>();
    let snapshot = serde_json::json!({
        "code": "conversation_candidate_snapshot", "snapshot_token": "1:2:2",
        "generation": 1, "stream_epoch": 2, "revision": 2, "run_incarnation": "run",
        "pairing_evidence_id": "pairing", "complete": true,
        "conversations": [{
            "google_conversation_id": "g-weekend", "conversation_type": 2, "conversation_status": 1,
            "classification": "eligible", "group": true, "visible_non_self_count": 2,
            "last_message_ms": now, "participants": participants, "name": "Weekend",
            "is_group_chat": true, "read_only": false, "invisible_participant_count": 0,
            "member_digest": "digest-3"
        }]
    });
    phone
        .ingest_group_candidates(&snapshot.to_string(), now)
        .unwrap();
    replay_linked_reply_outbox(&phone, &desktop);
    assert_ne!(
        desktop
            .linked_group(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
        request.expected_member_revision.clone().unwrap()
    );
    let result = queue_prepared_draft_send(&desktop, &prepared, Some(&gateways))
        .unwrap_or_else(|_| panic!("expected refusal result"));
    assert!(!result.accepted);
    assert_eq!(result.reason.as_deref(), Some("members_changed"));
    replay_linked_reply_outbox(&desktop, &phone);
    assert!(phone.pending_automatic_commands().unwrap().is_empty());
}

#[test]
fn unlinked_carrier_mms_reply_keeps_mms_context() {
    use peppy_client_core::IncomingMms;
    let fixture = fixture();
    let captured = fixture
        .client
        .capture_incoming_mms(IncomingMms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "carrier message".into(),
            provider_message_id: Some("carrier-only".into()),
            imported: false,
            attachment_ids: vec![],
            recipients: vec!["+14155552672".into()],
            subject: None,
        })
        .unwrap();
    assert!(
        fixture
            .client
            .linked_group(captured.conversation_id)
            .unwrap()
            .is_none()
    );
    let expected = fixture
        .client
        .mms_reply_context(captured.conversation_id)
        .unwrap()
        .recipients;
    let actual = conversation_context(&fixture.client, captured.conversation_id)
        .unwrap_or_else(|_| panic!("MMS context"));
    assert_eq!(actual, (expected, Some(Transport::Mms)));
}

#[test]
fn linked_group_reply_uses_roster_after_carrier_mms() {
    use peppy_client_core::IncomingMms;

    let (_directory, desktop, _phone, conversation) = linked_reply_clients(Direction::Incoming);
    desktop
        .capture_incoming_mms(IncomingMms {
            conversation_id: Some(conversation),
            sender_address: "+14155552671".into(),
            body: "carrier message".into(),
            provider_message_id: Some("carrier-message".into()),
            imported: false,
            attachment_ids: vec![],
            recipients: vec!["+14155552673".into()],
            subject: None,
        })
        .unwrap();
    let latest = desktop.latest_message(conversation).unwrap().unwrap();
    assert_eq!(latest.payload.transport, Transport::Mms);
    let expected = desktop.mms_reply_context(conversation).unwrap().recipients;
    assert_ne!(
        expected,
        desktop.group_view(conversation).unwrap().unwrap().members
    );
    let request = linked_reply_draft(&desktop, conversation);
    let prepared = prepared(prepare_draft_send(
        &desktop,
        &request,
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    assert_eq!(
        prepared.recipient_ids,
        desktop.linked_group(conversation).unwrap().unwrap().members
    );
}

#[test]
fn group_send_writes_the_roster_and_queues_one_command() {
    let fixture = fixture();
    let draft = saved_draft(&fixture.client, vec!["+14155552671", "+14155552672"]);
    let gateways = [gateway(GatewayAvailability::Connected)];
    let mut group = input(&draft);
    group.group_name = Some("Weekend".into());

    let sent = send_draft(&fixture.client, &group, Some(&gateways))
        .ok()
        .expect("group send is accepted");

    assert!(sent.accepted);
    assert_eq!(sent.reason, None);
    assert!(sent.group.is_none());
    let view = fixture
        .client
        .group_view(draft.conversation_id)
        .unwrap()
        .expect("the first group send writes the roster");
    assert_eq!(view.name.as_deref(), Some("Weekend"));
    assert_eq!(view.members.len(), 2);
    assert!(view.can_create);
}

#[test]
fn stale_member_revision_is_refused_locally_before_queueing() {
    let (fixture, conversation, draft) = stale_roster_draft();
    let client = &fixture.client;
    let current = client.group_view(conversation).unwrap().unwrap();
    let messages_before = client.messages(conversation).unwrap().len();
    let mut stale = input(&draft);
    stale.expected_member_revision = Some("0".into());

    let refused = send_draft(
        client,
        &stale,
        Some(&[gateway(GatewayAvailability::Connected)]),
    )
    .ok()
    .unwrap();

    assert!(!refused.accepted);
    assert_eq!(refused.status, "failed-before-submit");
    assert_eq!(refused.reason.as_deref(), Some("members_changed"));
    let saved = client.compose_draft(draft.draft_id).unwrap().unwrap();
    assert_eq!(refused.revision, Some(saved.revision.to_string()));
    assert_eq!(
        refused.group,
        Some(GroupRefusalView {
            members: NEW_ROSTER.iter().map(|s| (*s).to_owned()).collect(),
            member_revision: current.member_revision.to_string(),
        })
    );
    assert_eq!(
        client.messages(conversation).unwrap().len(),
        messages_before
    );

    let mut follow_up = input(&saved);
    follow_up.expected_member_revision = refused
        .group
        .as_ref()
        .map(|group| group.member_revision.clone());
    let sent = send_draft(
        client,
        &follow_up,
        Some(&[gateway(GatewayAvailability::Connected)]),
    )
    .ok()
    .unwrap();
    assert!(sent.accepted);
    assert_eq!(sent_reply_recipients(client, conversation), NEW_ROSTER);
}

#[test]
fn substituted_roster_sends_with_a_matching_member_revision() {
    let (fixture, conversation, draft) = stale_roster_draft();
    let client = &fixture.client;
    let current = client.group_view(conversation).unwrap().unwrap();
    let mut matching = input(&draft);
    matching.expected_member_revision = Some(current.member_revision.to_string());

    let prepared = prepared(prepare_draft_send(
        client,
        &matching,
        Some(&[gateway(GatewayAvailability::Connected)]),
    ));
    assert_eq!(prepared.recipient_ids, NEW_ROSTER);
    assert_eq!(
        client
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .recipients,
        NEW_ROSTER
    );

    matching.expected_revision = prepared.expected_revision;
    let sent = send_draft(
        client,
        &matching,
        Some(&[gateway(GatewayAvailability::Connected)]),
    )
    .ok()
    .unwrap();

    assert!(sent.accepted);
    assert_eq!(sent.reason, None);
    assert_eq!(sent_reply_recipients(client, conversation), NEW_ROSTER);
}

/// The request carrying the group's current member revision, as a composer that saw the roster sends it.
fn with_current_roster(
    client: &Client,
    conversation: ConversationId,
    mut request: DraftInput,
) -> DraftInput {
    request.expected_member_revision = Some(
        client
            .group_view(conversation)
            .unwrap()
            .unwrap()
            .member_revision
            .to_string(),
    );
    request
}

/// Recipients of the most recent reply sent from `stale_roster_draft`.
fn sent_reply_recipients(client: &Client, conversation: ConversationId) -> Vec<String> {
    client
        .messages(conversation)
        .unwrap()
        .into_iter()
        .rev()
        .find(|message| message.payload.body == "reply")
        .expect("a reply was queued")
        .payload
        .recipients
}

#[test]
fn absent_member_revision_refuses_stale_stored_recipients() {
    let (fixture, conversation, draft) = stale_roster_draft();
    let client = &fixture.client;
    let gateways = [gateway(GatewayAvailability::Connected)];

    let refusal = match prepare_draft_send(client, &input(&draft), Some(&gateways)) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected members-changed refusal"),
    };
    let group = client.group_view(conversation).unwrap().unwrap();
    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    let refused_group = refusal.group.unwrap();
    assert_eq!(refused_group.members, NEW_ROSTER);
    assert_eq!(
        refused_group.member_revision,
        group.member_revision.to_string()
    );
    assert_eq!(
        refusal.revision.as_deref(),
        Some(draft.revision.to_string().as_str())
    );
    assert_eq!(
        client
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .recipients,
        OLD_ROSTER
    );

    assert!(
        client
            .messages(conversation)
            .unwrap()
            .iter()
            .all(|message| message.payload.body != "reply")
    );
}

#[test]
fn prepare_refuses_a_stale_member_revision_before_gateway_admission() {
    let (fixture, conversation, draft) = stale_roster_draft();
    let client = &fixture.client;
    let mut stale = input(&draft);
    stale.expected_member_revision = Some("0".into());

    let refusal = match prepare_draft_send(
        client,
        &stale,
        Some(&[gateway(GatewayAvailability::Connected)]),
    ) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected members-changed refusal"),
    };

    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    assert_eq!(refusal.group.unwrap().members, NEW_ROSTER);
    assert_eq!(
        client.group_view(conversation).unwrap().unwrap().members,
        NEW_ROSTER
    );
    assert_eq!(
        client
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .recipients,
        OLD_ROSTER
    );
}

#[test]
fn compose_intent_with_stale_roster_revision_is_invalid() {
    let (fixture, conversation, _) = stale_roster_draft();
    let client = &fixture.client;
    let intent = client
        .begin_compose_intent(
            conversation,
            NEW_ROSTER.iter().map(|s| (*s).to_owned()).collect(),
        )
        .unwrap();
    let saved = client
        .save_compose_draft(
            intent.draft_id,
            intent.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "intent".into(),
                recipients: NEW_ROSTER.iter().map(|s| (*s).to_owned()).collect(),
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    assert!(client.compose_draft_is_new(saved.draft_id).unwrap());
    let mut stale = input(&saved);
    stale.expected_member_revision = Some("0".into());

    let result = send_draft(
        client,
        &stale,
        Some(&[gateway(GatewayAvailability::Connected)]),
    );

    assert!(matches!(
        result,
        Err(ComposeError::Ui {
            code: "invalid-recipient",
            ..
        })
    ));
    assert_eq!(
        client
            .compose_draft(saved.draft_id)
            .unwrap()
            .unwrap()
            .revision,
        saved.revision
    );
}

/// Moves a new draft from its own conversation into `captured`'s, which leaves its old ID
/// redirected to the origin conversation.
fn redirected_draft(client: &Client, captured: &ConversationId) -> (ComposeDraft, ComposeDraft) {
    let origin = client
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "kept".into(),
            recipients: vec!["+14155552672".into()],
            attachment_ids: vec![],
            route: None,
        })
        .unwrap();
    let moved = client
        .save_compose_draft(
            origin.draft_id,
            origin.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "kept".into(),
                recipients: vec!["+14155552671".into()],
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    assert_eq!(moved.conversation_id, *captured);
    assert_ne!(origin.conversation_id, *captured);
    assert!(client.compose_draft(origin.draft_id).unwrap().is_none());
    (origin, moved)
}

fn history_conversation(client: &Client) -> ConversationId {
    client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("intent-redirect".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id
}

#[test]
fn end_compose_intent_refuses_a_redirected_id_from_another_conversation() {
    let fixture = fixture();
    let client = &fixture.client;
    let captured = history_conversation(client);
    let (origin, moved) = redirected_draft(client, &captured);
    let before = client.compose_draft(moved.draft_id).unwrap();

    let refused = end_compose_intent(
        client,
        &EndComposeIntentInput {
            id: origin.draft_id.to_string(),
            conversation_id: captured.to_string(),
            expected_revision: origin.revision.to_string(),
            return_to_conversation_id: None,
        },
    );

    assert!(matches!(
        refused,
        Err(ComposeError::Ui {
            code: "invalid-draft",
            ..
        })
    ));
    assert_eq!(client.compose_draft(moved.draft_id).unwrap(), before);
}

#[test]
fn end_compose_intent_reaches_core_for_a_redirected_id_of_its_origin() {
    let fixture = fixture();
    let client = &fixture.client;
    let captured = history_conversation(client);
    let (origin, moved) = redirected_draft(client, &captured);

    let result = end_compose_intent(
        client,
        &EndComposeIntentInput {
            id: origin.draft_id.to_string(),
            conversation_id: origin.conversation_id.to_string(),
            expected_revision: origin.revision.to_string(),
            return_to_conversation_id: None,
        },
    );

    assert!(matches!(
        result,
        Err(ComposeError::Core(CoreError::DraftMoved {
            draft_id,
            conversation_id,
            ..
        })) if draft_id == moved.draft_id && conversation_id == captured
    ));
}

/// A conversation whose only history is one media message to `OLD_ROSTER`, marked as RCS-sent,
/// with no carrier group history, linked to a live group by a snapshot of `OLD_ROSTER`.
fn rcs_only_group() -> (Fixture, ConversationId) {
    let fixture = fixture_for_device(GATEWAY_ID.parse().unwrap());
    let client = &fixture.client;
    let conversation = ConversationId::new();
    let source = fixture._directory.path().join("history.bin");
    std::fs::write(&source, b"media").unwrap();
    let attachment = client
        .prepare_attachment(&source, "image/jpeg", "photo.jpg")
        .unwrap();
    let queued = client
        .queue_mms(
            peppy_client_core::OutgoingMms {
                conversation_id: conversation,
                recipients: OLD_ROSTER.iter().map(|s| (*s).into()).collect(),
                body: "history".into(),
                attachment_ids: vec![attachment.attachment_id],
                subject: None,
            },
            parse_route(GATEWAY_ID, "sim").ok().unwrap(),
        )
        .unwrap();
    let db = rusqlite::Connection::open(fixture._directory.path().join("compose.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute(
        "INSERT INTO rcs_media_send_status(message_id,attachment_index,state) VALUES(?,0,'sent')",
        [queued.message_id.to_string()],
    )
    .unwrap();
    assert_eq!(
        conversation_context(client, conversation).ok().unwrap().1,
        Some(Transport::Rcs)
    );
    assert_eq!(
        client
            .ingest_group_candidates(&group_snapshot(&OLD_ROSTER, 1), 1000)
            .unwrap()
            .linked,
        1
    );
    (fixture, conversation)
}

/// A reply draft to the group with no stored recipients, as the composer opens it.
fn empty_reply(client: &Client, conversation: ConversationId) -> ComposeDraft {
    let draft = client.create_compose_draft(Some(conversation)).unwrap();
    client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "reply".into(),
                recipients: vec![],
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap()
}

#[test]
fn rcs_only_group_reply_follows_the_composers_revision() {
    let (fixture, conversation) = rcs_only_group();
    let client = &fixture.client;
    let gateways = [gateway(GatewayAvailability::Connected)];
    assert_eq!(
        client.group_view(conversation).unwrap().unwrap().state,
        GroupLinkState::Live
    );

    // The composer saw revision 1 (OLD_ROSTER) and sends with it: the current roster is used.
    let draft = empty_reply(client, conversation);
    let shown = client.group_view(conversation).unwrap().unwrap();
    let mut matching = input(&draft);
    matching.expected_member_revision = Some(shown.member_revision.to_string());
    let first = prepared(prepare_draft_send(client, &matching, Some(&gateways)));
    assert_eq!(first.recipient_ids, OLD_ROSTER);
    matching.expected_revision = first.expected_revision.clone();
    let sent = send_draft(client, &matching, Some(&gateways)).ok().unwrap();
    assert!(sent.accepted);
    assert_eq!(sent_reply_recipients(client, conversation), OLD_ROSTER);

    // The roster changes; a composer that saw the new revision sends to the new roster.
    client
        .ingest_group_candidates(&group_snapshot(&NEW_ROSTER, 2), 1001)
        .unwrap();
    let draft = empty_reply(client, conversation);
    let shown = client.group_view(conversation).unwrap().unwrap();
    let mut current = input(&draft);
    current.expected_member_revision = Some(shown.member_revision.to_string());
    let fresh = prepared(prepare_draft_send(client, &current, Some(&gateways)));
    assert_eq!(fresh.recipient_ids, NEW_ROSTER);

    // Absent expectation: no substitution, and derived history recipients (`OLD_ROSTER`) do
    // not match `NEW_ROSTER`, so prepare refuses before mutating or queueing the draft.
    let draft = empty_reply(client, conversation);
    let refusal = match prepare_draft_send(client, &input(&draft), Some(&gateways)) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected members-changed refusal"),
    };
    assert!(!refusal.accepted);
    assert_eq!(refusal.reason.as_deref(), Some("members_changed"));
    let view = refusal.group.expect("the current roster");
    assert_eq!(view.members, NEW_ROSTER);
    assert_eq!(view.member_revision, shown.member_revision.to_string());
    assert_eq!(
        client
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .revision,
        draft.revision
    );
}

#[test]
fn withdrawn_linked_group_is_refused_before_saving_or_falling_back() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let request = linked_reply_draft(&desktop, conversation);
    let draft_id: DraftId = request.id.parse().unwrap();
    let original_draft = desktop.compose_draft(draft_id).unwrap().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let participants = ["+14155550100", "+14155552671", "+14155552672"]
        .into_iter()
        .enumerate()
        .map(|(index, number)| {
            serde_json::json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number,
                "participant_id_present": true, "number_present": true,
                "visible": true, "self": index == 0,
                "canonical_address": number, "canonical_address_present": true,
                "display_name": ""
            })
        })
        .collect::<Vec<_>>();
    let snapshot = serde_json::json!({
        "code": "conversation_candidate_snapshot", "snapshot_token": "1:2:2",
        "generation": 1, "stream_epoch": 2, "revision": 2, "run_incarnation": "run",
        "pairing_evidence_id": "pairing", "complete": true,
        "conversations": [{
            "google_conversation_id": "g-weekend", "conversation_type": 2,
            "conversation_status": 1, "classification": "eligible", "group": true,
            "visible_non_self_count": 2, "last_message_ms": now,
            "participants": participants, "name": "Weekend", "is_group_chat": true,
            "read_only": true, "invisible_participant_count": 0,
            "member_digest": "digest-2"
        }]
    });
    phone
        .ingest_group_candidates(&snapshot.to_string(), now)
        .unwrap();
    replay_linked_reply_outbox(&phone, &desktop);
    assert_eq!(
        desktop.group_view(conversation).unwrap().unwrap().state,
        GroupLinkState::Withdrawn
    );

    let gateways = [gateway(GatewayAvailability::Connected)];
    let refusal = match prepare_draft_send(&desktop, &request, Some(&gateways)) {
        Ok(PreparedDraftSend::Refused(view)) => view,
        _ => panic!("expected withdrawn refusal"),
    };
    assert!(!refusal.accepted);
    assert_eq!(refusal.status, "failed-before-submit");
    assert_eq!(refusal.reason.as_deref(), Some("withdrawn"));
    assert_eq!(
        refusal.revision.as_deref(),
        Some(request.expected_revision.as_str())
    );
    assert!(refusal.group.is_none());
    assert_eq!(
        desktop.compose_draft(draft_id).unwrap().unwrap(),
        original_draft
    );
    replay_linked_reply_outbox(&desktop, &phone);
    assert!(phone.pending_automatic_commands().unwrap().is_empty());
}

#[test]
fn linked_group_send_clears_draft_recipients_for_next_reply_after_roster_change() {
    let (_directory, desktop, phone, conversation) = linked_reply_clients(Direction::Incoming);
    let first_request = linked_reply_draft(&desktop, conversation);
    let draft_id: DraftId = first_request.id.parse().unwrap();
    let gateways = [gateway(GatewayAvailability::Connected)];

    let sent = send_draft(&desktop, &first_request, Some(&gateways))
        .ok()
        .expect("first linked group send succeeds");
    assert!(sent.accepted);
    replay_linked_reply_outbox(&desktop, &phone);
    assert_eq!(phone.pending_automatic_commands().unwrap().len(), 1);

    let cleared = desktop.compose_draft(draft_id).unwrap().unwrap();
    assert!(cleared.text.is_empty());
    assert!(cleared.recipients.is_empty());

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let updated_members = ["+14155552672", "+14155552673"];
    let participants = ["+14155550100", "+14155552672", "+14155552673"]
        .into_iter()
        .enumerate()
        .map(|(index, number)| {
            serde_json::json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number,
                "participant_id_present": true, "number_present": true,
                "visible": true, "self": index == 0,
                "canonical_address": number, "canonical_address_present": true,
                "display_name": ""
            })
        })
        .collect::<Vec<_>>();
    let snapshot = serde_json::json!({
        "code": "conversation_candidate_snapshot", "snapshot_token": "1:2:2",
        "generation": 1, "stream_epoch": 2, "revision": 2, "run_incarnation": "run",
        "pairing_evidence_id": "pairing", "complete": true,
        "conversations": [{
            "google_conversation_id": "g-weekend", "conversation_type": 2,
            "conversation_status": 1, "classification": "eligible", "group": true,
            "visible_non_self_count": 2, "last_message_ms": now,
            "participants": participants, "name": "Weekend", "is_group_chat": true,
            "read_only": false, "invisible_participant_count": 0,
            "member_digest": "digest-3"
        }]
    });
    phone
        .ingest_group_candidates(&snapshot.to_string(), now)
        .unwrap();
    replay_linked_reply_outbox(&phone, &desktop);
    let updated_group = desktop.group_view(conversation).unwrap().unwrap();
    assert_eq!(updated_group.members, updated_members);

    let next_draft = desktop
        .save_compose_draft(
            cleared.draft_id,
            cleared.revision,
            ComposeDraftUpdate {
                text: "second reply".into(),
                recipients: cleared.recipients,
                ..Default::default()
            },
        )
        .unwrap();
    let mut next_request = input(&next_draft);
    next_request.expected_member_revision = Some(updated_group.member_revision.to_string());

    let prepared = prepared(prepare_draft_send(&desktop, &next_request, Some(&gateways)));
    assert_eq!(prepared.recipient_ids, updated_members);
    let second_sent = queue_prepared_draft_send(&desktop, &prepared, Some(&gateways))
        .ok()
        .expect("second linked group send succeeds");
    assert!(second_sent.accepted);
    replay_linked_reply_outbox(&desktop, &phone);
    let commands = phone.pending_automatic_commands().unwrap();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[1].message.recipients, updated_members);
}
