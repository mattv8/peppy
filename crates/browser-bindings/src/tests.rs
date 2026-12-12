use super::*;
use peppy_client_core::{
    Client, ClientConfig, ComposeDraftUpdate, Cursor, DatabaseKey, DraftId, GatewayRoute,
    IncomingSms, OutgoingSms, RcsCapabilityState, RcsEligibility, RcsEligibilityProjection,
    RcsLinkStatusEvent,
};
use peppy_crypto::{create_vault_check_header, derive_root_key};

fn value(response: &str) -> Value {
    let response: Value = serde_json::from_str(response).unwrap();
    assert_eq!(response["ok"], true, "{response}");
    response["value"].clone()
}

fn open(core: &mut BrowserCore, vault: VaultId, device: DeviceId, key: [u8; 32]) {
    value(&core.dispatch(&json!({"command":"open","args":{"vaultId":vault.to_string(),"deviceId":device.to_string(),"databaseKey":key,"origin":"https://peppy.test/","deviceRole":"device"}}).to_string()));
}

fn database_files(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push((path.clone(), std::fs::read(path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn snapshot_projects_only_the_current_selected_conversation_for_a_valid_gateway() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let gateway = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile.clone(),"header":header.clone(),"passphrase":"passphrase"}}).to_string(),
        ));
    let conversation = core
        .client()
        .unwrap()
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "message".into(),
            provider_message_id: Some("rcs-snapshot".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let now = now_ms();
    let gateway_directory = tempfile::tempdir().unwrap();
    let gateway_core = Client::open(
        ClientConfig {
            database_path: gateway_directory.path().join("gateway.db"),
            vault_id: vault,
            device_id: gateway,
        },
        DatabaseKey::new(&[3; 32]).unwrap(),
    )
    .unwrap();
    gateway_core
        .unlock(&profile, &header, "passphrase")
        .unwrap();
    gateway_core
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 99,
                linked_since_ms: Some(now),
            },
            &[RcsEligibilityProjection {
                conversation_id: conversation,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 99,
                mapping_revision: i64::MAX as u64,
                observed_at_ms: now,
                gateway_device_id: gateway,
            }],
            now,
        )
        .unwrap();
    for (index, envelope) in gateway_core.pending_outbox().unwrap().iter().enumerate() {
        core.client()
            .unwrap()
            .ingest(envelope, Cursor(index as u64 + 1))
            .unwrap();
    }
    core.client().unwrap().apply_pending(100).unwrap();
    value(&core.dispatch(
            &json!({"command":"set_host_context","args":{"gateways":[{"id":gateway,"name":"Gateway","simId":"sim","online":true,"simulated":false,"supportsSms":true,"supportsMms":false}]}}).to_string(),
        ));

    let cached_snapshot = value(&core.dispatch(
        &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
    ));
    assert!(cached_snapshot["rcsStatus"].is_null());
    value(&core.dispatch(
            &json!({"command":"_worker_apply_server_context","args":{
                "connection":"connected",
                "devices":{"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]},
                "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"unavailable"}]}}]}
            }}).to_string(),
        ));

    let before_snapshot = database_files(root.path());
    let snapshot = value(&core.dispatch(
        &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
    ));
    assert_eq!(database_files(root.path()), before_snapshot);
    assert_eq!(
        snapshot["rcsStatus"]["gateways"][0]["gatewayId"],
        gateway.to_string()
    );
    assert_eq!(
        snapshot["rcsStatus"]["eligibilities"][0]["conversationId"],
        conversation.to_string()
    );
    assert_eq!(
        snapshot["rcsStatus"]["eligibilities"][0]["eligibility"],
        "eligible"
    );
    assert_eq!(
        snapshot["rcsStatus"]["eligibilities"][0]["mappingRevision"],
        (i64::MAX as u64).to_string()
    );
    assert!(snapshot["rcsStatus"]["gateways"][0]["featureBits"].is_null());
    assert!(snapshot["rcsStatus"]["eligibilities"][0]["featureBits"].is_null());
    value(&core.dispatch(&json!({"command":"begin_compose_intent","args":{"conversationId":conversation,"recipientIds":["+15555550101"]}}).to_string()));
    let snapshot = value(&core.dispatch(
        &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
    ));
    assert_eq!(snapshot["conversations"][0]["composeIntent"], true);
    assert_eq!(snapshot["conversations"][0]["draftOnly"], false);
    assert_eq!(
        snapshot["rcsStatus"]["eligibilities"][0]["conversationId"],
        conversation.to_string()
    );
    assert_eq!(
        snapshot["rcsStatus"]["eligibilities"][0]["eligibility"],
        "eligible"
    );
    for connection in ["key-mismatch", "error"] {
        value(&core.dispatch(
                &json!({"command":"_worker_apply_server_context","args":{"connection":connection,"devices":null,"capabilities":null}}).to_string(),
            ));
        let unavailable_snapshot = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert!(unavailable_snapshot["rcsStatus"].is_null());
        value(&core.dispatch(
                &json!({"command":"_worker_apply_server_context","args":{
                    "connection":"connected",
                    "devices":{"devices":[
                        {"device_id":device,"role":"device","revoked":false},
                        {"device_id":gateway,"role":"gateway","revoked":false}
                    ]},
                    "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"unavailable"}]}}]}
                }}).to_string(),
            ));
    }
    for invalid_conversation in [
        ConversationId::new().to_string(),
        "not-a-conversation".into(),
    ] {
        let snapshot = value(
            &core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":invalid_conversation}})
                    .to_string(),
            ),
        );
        assert!(
            snapshot["rcsStatus"]["eligibilities"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    value(
        &core.dispatch(
            &json!({"command":"_worker_apply_server_context","args":{
                "connection":"connected",
                "devices":{"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":true}
                ]},
                "capabilities":{"capabilities":[]}
            }})
            .to_string(),
        ),
    );
    let revoked_snapshot = value(&core.dispatch(
        &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
    ));
    assert!(revoked_snapshot["rcsStatus"].is_null());
    value(&core.dispatch(r#"{"command":"close","args":{}}"#));
    open(&mut core, vault, device, [7; 32]);
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
    value(&core.dispatch(
            &json!({"command":"set_host_context","args":{"connection":"connected","origin":"https://peppy.test/","deviceRole":"device","gateways":[{"id":device,"name":"Gateway","simId":"sim-1","online":true,"simulated":true,"supportsSms":true,"supportsMms":true}]}}).to_string(),
        ));
    value(&core.dispatch(
        r#"{"command":"set_server_compaction_support","args":{"supported":true,"active":true}}"#,
    ));
    core.client()
        .unwrap()
        .set_server_compaction_state(true, true)
        .unwrap();
    let reopened_snapshot = value(&core.dispatch(
        &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
    ));
    assert!(reopened_snapshot["rcsStatus"].is_null());
}

#[test]
fn snapshot_does_not_project_rcs_eligibility_for_an_implicit_draft_only_selection() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let gateway = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, gateway, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
    let draft = value(&core.dispatch(
            &json!({"command":"save_draft","args":{"id":"","conversationId":"","text":"draft","recipientIds":["+15555550101"],"attachmentIds":[],"gatewayId":gateway,"simId":"sim","expectedRevision":"0"}}).to_string(),
        ));
    let conversation: ConversationId = draft["conversationId"].as_str().unwrap().parse().unwrap();
    let now = now_ms();
    core.client()
        .unwrap()
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[RcsEligibilityProjection {
                conversation_id: conversation,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: now,
                gateway_device_id: gateway,
            }],
            now,
        )
        .unwrap();
    value(&core.dispatch(
            &json!({"command":"_worker_apply_server_context","args":{"connection":"connected","devices":{"devices":[{"device_id":gateway,"role":"gateway","revoked":false}]},"capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"unavailable"}]}}]}}}).to_string(),
        ));
    let before_snapshot = database_files(root.path());
    let snapshot = value(&core.dispatch(r#"{"command":"snapshot","args":{}}"#));

    assert_eq!(snapshot["conversations"][0]["draftOnly"], true);
    assert_eq!(snapshot["conversations"][0]["composeIntent"], true);
    assert!(
        snapshot["rcsStatus"]["eligibilities"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(database_files(root.path()), before_snapshot);
}

#[test]
fn draft_not_synced_has_a_retryable_browser_error() {
    let failure = core(CoreError::DraftNotSynced);
    assert_eq!(failure.code, "draft-not-synced");
    assert!(failure.current_revision.is_none());
}

#[test]
fn malformed_and_unknown_requests_are_sanitized() {
    let mut core = BrowserCore::new(tempfile::tempdir().unwrap().path().to_path_buf());
    assert!(core.dispatch("not json").contains("invalid-request"));
    assert!(
        core.dispatch(r#"{"command":"pairing"}"#)
            .contains("unknown-command")
    );
}

#[test]
fn unread_batches_and_read_batch_dispatch_through_the_bounded_core_api() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
    let message = core
        .client()
        .unwrap()
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "unread".into(),
            provider_message_id: Some("mark-all-read".into()),
            imported: false,
        })
        .unwrap();

    assert_eq!(
        value(&core.dispatch(r#"{"command":"unread_message_batches","args":{}}"#)),
        json!([[message.message_id.to_string()]])
    );
    assert_eq!(
            value(&core.dispatch(
                &json!({"command":"mark_read_batch","args":{"messageIds":[message.message_id.to_string()]}}).to_string(),
            )),
            json!("1")
        );
    assert_eq!(
            value(&core.dispatch(
                &json!({"command":"mark_read_batch","args":{"messageIds":[message.message_id.to_string()]}}).to_string(),
            )),
            json!("0")
        );
    let rejected: Value = serde_json::from_str(
        &core.dispatch(r#"{"command":"unread_message_batches","args":{"unexpected":true}}"#),
    )
    .unwrap();
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["error"]["code"], "invalid-request");
    let invalid_id: Value = serde_json::from_str(
        &core.dispatch(r#"{"command":"mark_read_batch","args":{"messageIds":["not-an-id"]}}"#),
    )
    .unwrap();
    assert_eq!(invalid_id["ok"], false);
    assert_eq!(invalid_id["error"]["code"], "invalid-request");
    let oversized = (0..1001)
        .map(|_| MessageId::new().to_string())
        .collect::<Vec<_>>();
    let oversized: Value = serde_json::from_str(&core.dispatch(
        &json!({"command":"mark_read_batch","args":{"messageIds":oversized}}).to_string(),
    ))
    .unwrap();
    assert_eq!(oversized["ok"], false);
    assert_eq!(oversized["error"]["code"], "core");
}

#[test]
fn search_and_message_window_commands_are_typed_read_only_routes_and_locked_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);

    for request in [
        json!({"command":"search_local","args":{"query":"hello"}}),
        json!({"command":"load_message_window","args":{"direction":"refresh","conversationId":ConversationId::new(),"messageIds":[]}}),
    ] {
        let response: Value = serde_json::from_str(&core.dispatch(&request.to_string())).unwrap();
        assert_eq!(response["error"]["code"], "locked");
    }
    let malformed: Value = serde_json::from_str(
        &core.dispatch(r#"{"command":"advance_search_index","args":{"budgetRows":"100"}}"#),
    )
    .unwrap();
    assert_eq!(malformed["error"]["code"], "invalid-request");
}

#[test]
fn snapshot_follows_conversation_redirects_and_draft_ghosts() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let mut browser = BrowserCore::new(root.path().to_path_buf());
    open(&mut browser, vault, DeviceId::new(), [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&browser.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
    let client = browser.client().unwrap();
    let survivor = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "history".into(),
            provider_message_id: Some("redirect-test".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let ghost = client.create_compose_draft(None).unwrap().conversation_id;
    let source = ConversationId::new();
    let missing = ConversationId::new();
    let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    for (from, to) in [
        (ghost, survivor),
        (source, survivor),
        (missing, ConversationId::new()),
    ] {
        db.execute(
            "INSERT INTO conversation_merges(source_id, target_id) VALUES(?, ?)",
            rusqlite::params![from.to_string(), to.to_string()],
        )
        .unwrap();
    }
    for from in [ghost, source] {
        let snapshot =
            value(&browser.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":from}}).to_string(),
            ));
        assert_eq!(snapshot["activeConversationId"], survivor.to_string());
        assert_eq!(snapshot["requestedRedirect"]["from"], from.to_string());
        assert_eq!(snapshot["requestedRedirect"]["to"], survivor.to_string());
    }
    let snapshot = value(
        &browser
            .dispatch(&json!({"command":"snapshot","args":{"conversationId":missing}}).to_string()),
    );
    assert!(snapshot["activeConversationId"].is_null());
    assert!(snapshot.get("requestedRedirect").is_none());
}

#[test]
fn sqlcipher_search_and_refresh_window_return_canonical_views() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
    let message = core
        .client()
        .unwrap()
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "needle message".into(),
            provider_message_id: Some("search-window".into()),
            imported: false,
        })
        .unwrap();

    let search = value(
        &core.dispatch(
            &json!({"command":"search_local","args":{"query":"needle","kind":"message","limit":1}})
                .to_string(),
        ),
    );
    assert_eq!(search["items"][0]["kind"], "message");
    assert_eq!(
        search["items"][0]["messageId"],
        message.message_id.to_string()
    );
    let window = value(&core.dispatch(
            &json!({"command":"load_message_window","args":{"direction":"refresh","conversationId":message.conversation_id,"messageIds":[message.message_id]}}).to_string(),
        ));
    assert_eq!(
        window["conversationId"],
        message.conversation_id.to_string()
    );
    assert_eq!(window["messages"].as_array().unwrap().len(), 1);

    let full = value(
        &core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":message.conversation_id}})
                .to_string(),
        ),
    );
    let metadata = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":message.conversation_id,"metadataOnly":true}})
                .to_string(),
        ));
    let full_conversation = full["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|conversation| conversation["id"] == message.conversation_id.to_string())
        .unwrap();
    let metadata_conversation = metadata["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|conversation| conversation["id"] == message.conversation_id.to_string())
        .unwrap();
    for field in ["name", "preview", "participants"] {
        assert_eq!(metadata_conversation[field], full_conversation[field]);
    }
    assert!(
        metadata_conversation["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let invalid_metadata: Value = serde_json::from_str(
        &core.dispatch(r#"{"command":"snapshot","args":{"metadataOnly":"true"}}"#),
    )
    .unwrap();
    assert_eq!(invalid_metadata["error"]["code"], "invalid-request");
}

#[test]
fn host_context_accepts_all_scheduler_connection_classifications() {
    let mut core = BrowserCore::new(tempfile::tempdir().unwrap().path().to_path_buf());
    for connection in ["connected", "offline", "revoked", "key-mismatch", "error"] {
        value(&core.dispatch(
            &json!({"command":"set_host_context","args":{"connection":connection}}).to_string(),
        ));
    }
}

#[test]
fn generated_enrollment_secret_is_private_and_has_six_words() {
    let mut core = BrowserCore::new(tempfile::tempdir().unwrap().path().to_path_buf());
    let public: Value = serde_json::from_str(
        &core.dispatch(r#"{"command":"enrollment_generate_secret","args":{}}"#),
    )
    .unwrap();
    assert_eq!(public["ok"], false);
    assert_eq!(public["error"]["code"], "unknown-command");

    let private: Value = serde_json::from_str(
        &core.dispatch(r#"{"command":"_worker_enrollment_generate_secret","args":{}}"#),
    )
    .unwrap();
    assert_eq!(private["ok"], true);
    let passphrase = private["value"]["passphrase"].as_str().unwrap();
    assert_eq!(passphrase.split_whitespace().count(), 6);
    assert!(peppy_crypto::passphrase::passphrase_acceptable(passphrase));
}

#[test]
fn ffi_round_trip_returns_a_nul_terminated_error() {
    let request = br#"{"command":"not-supported","args":{}}"#;
    let pointer = peppy_browser_alloc(request.len());
    assert!(!pointer.is_null());
    // SAFETY: `pointer` is an allocation of `request.len()` bytes from this module.
    unsafe { std::ptr::copy_nonoverlapping(request.as_ptr(), pointer, request.len()) };
    let response = unsafe { peppy_browser_dispatch(pointer, request.len()) };
    assert!(!response.is_null());
    // SAFETY: response is a NUL-terminated C string returned by this module.
    let text = unsafe { std::ffi::CStr::from_ptr(response.cast()) }
        .to_str()
        .unwrap();
    assert!(text.contains("unknown-command"));
    // SAFETY: these pointers are returned by their corresponding allocation functions.
    unsafe { peppy_browser_free_request(pointer, request.len()) };
    // SAFETY: response is returned by `peppy_browser_dispatch`.
    unsafe { peppy_browser_free_response(response) };
}

#[test]
fn a_poisoned_owner_cannot_be_mistaken_for_a_handled_request_error() {
    let root = tempfile::tempdir().unwrap();
    let owner = Mutex::new(BrowserCore::new(root.path().to_owned()));
    let _ = std::panic::catch_unwind(|| {
        let _guard = owner.lock().unwrap();
        panic!("fixture owner trap");
    });
    let result: Value =
        serde_json::from_str(&dispatch_to_owner(&owner, r#"{"command":"snapshot"}"#)).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "core-poisoned");
    assert!(!result.to_string().contains("fixture owner trap"));
}

#[test]
fn real_sqlcipher_open_unlock_send_and_wrong_key_refusal() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    assert!(core.dispatch(&json!({"command":"open","args":{"vaultId":vault,"deviceId":device,"databaseKey":vec![7; 32],"origin":"https://user:secret@peppy.test/","deviceRole":"device"}}).to_string()).contains("invalid-request"));
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
    test_support::settle_setup_capability(core.client().unwrap(), &profile, "passphrase");
    value(&core.dispatch(&json!({"command":"set_host_context","args":{"connection":"connected","origin":"https://peppy.test/","deviceRole":"device","gateways":[{"id":device,"name":"Gateway","simId":"sim-1","online":true,"simulated":true,"supportsSms":true,"supportsMms":true}]}}).to_string()));
    let draft = value(&core.dispatch(&json!({"command":"save_draft","args":{"id":"","conversationId":"","text":"hello","recipientIds":["+15555550100"],"attachmentIds":[],"gatewayId":device,"simId":"sim-1","expectedRevision":"0"}}).to_string()));
    let sent = value(&core.dispatch(&json!({"command":"send_draft","args":{"id":draft["id"],"conversationId":draft["conversationId"],"text":draft["text"],"recipientIds":draft["recipientIds"],"attachmentIds":draft["attachmentIds"],"gatewayId":device,"simId":"sim-1","expectedRevision":draft["revision"]}}).to_string()));
    assert_eq!(sent["status"], "queued-local");
    assert_eq!(core.client().unwrap().pending_outbox().unwrap().len(), 1);
    let conversation = core
        .client()
        .unwrap()
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "0".into(),
            provider_message_id: Some("history-0".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    for index in 1..52 {
        core.client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: "+15555550101".into(),
                body: index.to_string(),
                provider_message_id: Some(format!("history-{index}")),
                imported: false,
            })
            .unwrap();
    }
    let initial = value(&core.dispatch(
        &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
    ));
    assert_eq!(
        initial["syncProgress"],
        json!({
            "phase": "current",
            "receivedThrough": "0",
            "processedThrough": "0",
        })
    );
    let view = initial["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["id"] == conversation.to_string())
        .unwrap();
    assert_eq!(
        view["messages"].as_array().unwrap().len(),
        HISTORY_PAGE_SIZE
    );
    assert_eq!(view["hasOlderMessages"], true);
    let anchor = view["messages"][0]["id"].as_str().unwrap();
    let page = value(&core.dispatch(
            &json!({"command":"load_history","args":{"conversationId":conversation,"beforeMessageId":anchor}}).to_string(),
        ));
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);
    assert_eq!(page["hasMore"], false);
    let refreshed = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation,"historyFromMessageId":anchor}}).to_string(),
        ));
    let refreshed_view = refreshed["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["id"] == conversation.to_string())
        .unwrap();
    assert_eq!(refreshed_view["hasOlderMessages"], true);
    let missing: Value = serde_json::from_str(&core.dispatch(
            &json!({"command":"load_history","args":{"conversationId":conversation,"beforeMessageId":Uuid::new_v4()}}).to_string(),
        ))
        .unwrap();
    assert_eq!(missing["ok"], false);
    value(&core.dispatch(r#"{"command":"close"}"#));
    assert!(core.dispatch(&json!({"command":"open","args":{"vaultId":vault,"deviceId":device,"databaseKey":vec![8; 32],"origin":"https://peppy.test/","deviceRole":"device"}}).to_string()).contains("database-key-mismatch"));
}

#[test]
fn draft_snapshot_and_cas_match_the_existing_ui_contract() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    let vault = VaultId::new();
    let device = DeviceId::new();
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
    let draft = value(&core.dispatch(&json!({"command":"save_draft","args":{"id":"","conversationId":"","text":"keep this draft","recipientIds":["+15555550100"],"attachmentIds":[],"gatewayId":device,"simId":"sim-1","expectedRevision":"0"}}).to_string()));
    let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(snapshot["conversations"][0]["id"], draft["conversationId"]);
    assert_eq!(snapshot["conversations"][0]["name"], "+15555550100");
    assert_eq!(
        snapshot["conversations"][0]["preview"],
        "Draft: keep this draft"
    );
    let update = json!({"id":draft["id"],"conversationId":draft["conversationId"],"text":"edited","recipientIds":["+15555550100"],"attachmentIds":[],"expectedRevision":draft["revision"]});
    let saved = value(&core.dispatch(&json!({"command":"save_draft","args":update}).to_string()));
    assert_eq!(saved["gatewayId"], device.to_string());
    assert_eq!(saved["simId"], "sim-1");
    let stale: Value = serde_json::from_str(
        &core.dispatch(&json!({"command":"save_draft","args":update}).to_string()),
    )
    .unwrap();
    assert_eq!(stale["error"]["code"], "stale-draft");
    assert_eq!(stale["error"]["currentRevision"], saved["revision"]);
    let mut wrong_conversation = update;
    wrong_conversation["expectedRevision"] = saved["revision"].clone();
    wrong_conversation["conversationId"] = json!(ConversationId::new());
    let rejected: Value = serde_json::from_str(
        &core.dispatch(&json!({"command":"save_draft","args":wrong_conversation}).to_string()),
    )
    .unwrap();
    assert_eq!(rejected["ok"], false);
    assert_eq!(
        core.client()
            .unwrap()
            .compose_draft(DraftId::from_str(saved["id"].as_str().unwrap()).unwrap())
            .unwrap()
            .unwrap()
            .revision
            .to_string(),
        saved["revision"].as_str().unwrap()
    );
}

#[test]
fn dispatch_marks_only_the_current_pending_draft_push_attempt() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    let vault = VaultId::new();
    let device = DeviceId::new();
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
    value(
        &core.dispatch(r#"{"command":"_worker_draft_sync_supported","args":{"supported":true}}"#),
    );
    value(&core.dispatch(r#"{"command":"_worker_draft_finish_bootstrap","args":{"draftIds":[]}}"#));
    let draft = core
        .client()
        .unwrap()
        .recipientless_compose_draft()
        .unwrap();
    let first = core
        .client()
        .unwrap()
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "first pending".into(),
                recipients: vec!["+15555550100".into()],
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    let current = value(&core.dispatch(r#"{"command":"_worker_draft_pending_pushes","args":{}}"#));
    let first_revision = current["pushes"][0]["revisionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let updated = core
        .client()
        .unwrap()
        .save_compose_draft(
            first.draft_id,
            first.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "updated".into(),
                recipients: vec!["+15555550100".into()],
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    let pushes = value(&core.dispatch(r#"{"command":"_worker_draft_pending_pushes","args":{}}"#));
    let current_revision = pushes["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|push| push["revisionId"] != first_revision)
        .unwrap()["revisionId"]
        .as_str()
        .unwrap();

    let stale: Value = serde_json::from_str(&core.dispatch(&json!({"command":"_worker_draft_mark_push_attempt","args":{"draftId":updated.draft_id,"revisionId":first_revision}}).to_string())).unwrap();
    assert_eq!(stale["ok"], true);
    assert_eq!(stale["value"]["attempted"], false);
    assert_eq!(
            value(&core.dispatch(&json!({"command":"_worker_draft_mark_push_attempt","args":{"draftId":updated.draft_id,"revisionId":current_revision}}).to_string()))["attempted"],
            true
        );
}

#[test]
fn initial_blank_save_reuses_the_recipientless_draft_without_overwriting_it() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    let device = DeviceId::new();
    open(&mut core, VaultId::new(), device, [7; 32]);

    let initial = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));
    let saved = value(&core.dispatch(
            &json!({"command":"save_draft","args":{"id":initial["id"],"conversationId":initial["conversationId"],"text":"keep this","recipientIds":[],"attachmentIds":[],"expectedRevision":initial["revision"]}}).to_string(),
        ));
    let reopened = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));

    assert_eq!(reopened["id"], saved["id"]);
    assert_eq!(reopened["text"], "keep this");
    let text_reopen: Value = serde_json::from_str(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"new content","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ))
        .unwrap();
    assert_eq!(text_reopen["error"]["code"], "draft-moved");
    assert_eq!(text_reopen["error"]["draftId"], saved["id"]);
    assert_eq!(
        text_reopen["error"]["conversationId"],
        saved["conversationId"]
    );
    let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(snapshot["conversations"][0]["recipientlessDraft"], true);
    assert_eq!(snapshot["conversations"][0]["draftOnly"], true);
}

#[test]
fn compose_intent_dispatch_preserves_established_conversation() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let conversation = core
        .client()
        .unwrap()
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "history".into(),
            provider_message_id: Some("intent-test".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let draft = value(&core.dispatch(&json!({"command":"begin_compose_intent","args":{"conversationId":conversation,"recipientIds":["+15555550101"]}}).to_string()));
    let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(snapshot["conversations"][0]["composeIntent"], true);
    assert_eq!(snapshot["conversations"][0]["draftOnly"], false);
    value(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":conversation,"expectedRevision":draft["revision"]}}).to_string()));
    let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(snapshot["conversations"][0]["composeIntent"], false);
}

#[test]
fn member_change_dispatch_refuses_unavailable_owner() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let result = value(&core.dispatch(&json!({"command":"request_group_member_change","args":{"conversationId":ConversationId::new(),"action":"add","member":"+15555550101"}}).to_string()));
    assert_eq!(result["accepted"], false);
    assert_eq!(result["reason"], "group_unavailable");
}

#[test]
fn member_change_requires_gateway_and_dispatches_admission_and_dismissal() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let gateway = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, vault, gateway, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
    let conversation = ConversationId::new();
    let client = core.client().unwrap();
    client
        .queue_mms(
            peppy_client_core::OutgoingMms {
                conversation_id: conversation,
                recipients: vec!["+14155552671".into(), "+14155552672".into()],
                body: "history".into(),
                attachment_ids: vec![],
                subject: None,
            },
            peppy_client_core::GatewayRoute::Carrier {
                gateway_device_id: gateway,
                subscription_id: "sim".into(),
            },
        )
        .unwrap();
    let participants = [
        ("+14155550100", true),
        ("+14155552671", false),
        ("+14155552672", false),
    ]
    .into_iter()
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
    let snapshot = json!({
        "code":"conversation_candidate_snapshot", "snapshot_token":"1:2:1",
        "generation":1, "stream_epoch":2, "revision":1, "run_incarnation":"run",
        "pairing_evidence_id":"pairing", "complete":true,
        "conversations":[{"google_conversation_id":"group", "conversation_type":2,
            "conversation_status":1, "classification":"eligible", "group":true,
            "visible_non_self_count":2, "last_message_ms":1000, "participants":participants,
            "name":"Group", "is_group_chat":true, "read_only":false,
            "invisible_participant_count":0, "member_digest":"digest"}]
    })
    .to_string();
    assert_eq!(
        client
            .ingest_group_candidates(&snapshot, 1000)
            .unwrap()
            .linked,
        1
    );
    client.publish_group_member_change_capability(true).unwrap();
    let browser_device = DeviceId::new();
    core.device_id = Some(browser_device);
    let request = |member: &str| {
        json!({"command":"request_group_member_change","args":{"conversationId":conversation,"action":"add","member":member}}).to_string()
    };
    let before = core.client().unwrap().pending_outbox_count().unwrap();
    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(
        projected["conversations"][0]["group"]["canChangeMembers"],
        false
    );
    assert_eq!(
        value(&core.dispatch(&request("+14155552673")))["reason"],
        "group_unavailable"
    );
    assert_eq!(
        core.client().unwrap().pending_outbox_count().unwrap(),
        before
    );
    value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"device","revoked":false}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
    let before = database_files(root.path());
    assert_eq!(
        value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"][0]["group"]["canChangeMembers"],
        false
    );
    assert_eq!(
        value(&core.dispatch(&request("+14155552673")))["reason"],
        "group_unavailable"
    );
    assert_eq!(database_files(root.path()), before);
    value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
    let before_snapshot = database_files(root.path());
    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(database_files(root.path()), before_snapshot);
    assert_eq!(
        projected["conversations"][0]["group"]["canChangeMembers"],
        true
    );
    assert_eq!(
        value(&core.dispatch(&request("+14155552671")))["reason"],
        "already_member"
    );
    value(
        &core.dispatch(
            r#"{"command":"_worker_apply_server_context","args":{"connection":"offline"}}"#,
        ),
    );
    assert_eq!(
        value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"][0]["group"]["canChangeMembers"],
        true
    );
    assert_eq!(
        value(&core.dispatch(&request("+14155552671")))["reason"],
        "already_member"
    );
    value(
        &core.dispatch(
            r#"{"command":"_worker_apply_server_context","args":{"connection":"error"}}"#,
        ),
    );
    assert_eq!(
        value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"][0]["group"]["canChangeMembers"],
        false
    );
    assert_eq!(
        value(&core.dispatch(&request("+14155552671")))["reason"],
        "group_unavailable"
    );
    value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
    let accepted = value(&core.dispatch(&request("+14155552673")));
    assert_eq!(accepted["accepted"], true);
    let request_id = accepted["requestId"].as_str().unwrap();
    let sending: Value = serde_json::from_str(
        &core.dispatch(
            &json!({"command":"dismiss_group_member_change","args":{"requestId":request_id}})
                .to_string(),
        ),
    )
    .unwrap();
    assert_eq!(sending["error"]["code"], "invalid-request");
    let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
    )
    .unwrap();
    db.execute("UPDATE group_member_change_requests SET state='not_done', refusal='busy' WHERE request_id=?", [request_id]).unwrap();
    value(
        &core.dispatch(
            &json!({"command":"dismiss_group_member_change","args":{"requestId":request_id}})
                .to_string(),
        ),
    );
    assert!(
        core.client()
            .unwrap()
            .own_group_member_changes(conversation)
            .unwrap()
            .is_empty()
    );
    value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":true}]},
            "capabilities":{"capabilities":[]}
        }}).to_string()));
    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(
        projected["conversations"][0]["group"]["canChangeMembers"],
        false
    );
    assert_eq!(
        value(&core.dispatch(&request("+14155552674")))["reason"],
        "group_unavailable"
    );
}

#[test]
fn dismiss_member_change_dispatch_validates_request_id() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let response: Value =
        serde_json::from_str(&core.dispatch(
            r#"{"command":"dismiss_group_member_change","args":{"requestId":"invalid"}}"#,
        ))
        .unwrap();
    assert_eq!(response["error"]["code"], "invalid-request");
}

#[test]
fn name_change_dispatch_validates_input() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let invalid_conversation = json!({"command":"request_group_name_change","args":{"conversationId":"invalid","name":"Team"}});
    let response: Value =
        serde_json::from_str(&core.dispatch(&invalid_conversation.to_string())).unwrap();
    assert_eq!(response["error"]["code"], "invalid-request");
    let invalid_request =
        json!({"command":"dismiss_group_name_change","args":{"requestId":"invalid"}});
    let response: Value =
        serde_json::from_str(&core.dispatch(&invalid_request.to_string())).unwrap();
    assert_eq!(response["error"]["code"], "invalid-request");
}

#[test]
fn set_conversation_nickname_dispatch_validates_conversation_id() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let response: Value = serde_json::from_str(&core.dispatch(
        r#"{"command":"set_conversation_nickname","args":{"conversationId":"invalid","nickname":"Mom"}}"#,
    ))
    .unwrap();
    assert_eq!(response["error"]["code"], "invalid-request");
}

#[test]
fn name_change_requires_gateway_and_dispatches_request_and_dismissal() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let gateway = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, vault, gateway, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
    let conversation = ConversationId::new();
    let client = core.client().unwrap();
    client
        .queue_mms(
            peppy_client_core::OutgoingMms {
                conversation_id: conversation,
                recipients: vec!["+14155552671".into(), "+14155552672".into()],
                body: "history".into(),
                attachment_ids: vec![],
                subject: None,
            },
            peppy_client_core::GatewayRoute::Carrier {
                gateway_device_id: gateway,
                subscription_id: "sim".into(),
            },
        )
        .unwrap();
    let participants = [
        ("+14155550100", true),
        ("+14155552671", false),
        ("+14155552672", false),
    ]
    .into_iter()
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
    let snapshot = json!({
        "code":"conversation_candidate_snapshot", "snapshot_token":"1:2:1",
        "generation":1, "stream_epoch":2, "revision":1, "run_incarnation":"run",
        "pairing_evidence_id":"pairing", "complete":true,
        "conversations":[{"google_conversation_id":"group", "conversation_type":2,
            "conversation_status":1, "classification":"eligible", "group":true,
            "visible_non_self_count":2, "last_message_ms":1000, "participants":participants,
            "name":"Group", "is_group_chat":true, "read_only":false,
            "invisible_participant_count":0, "member_digest":"digest"}]
    })
    .to_string();
    assert_eq!(
        client
            .ingest_group_candidates(&snapshot, 1000)
            .unwrap()
            .linked,
        1
    );
    client.publish_group_name_change_capability(true).unwrap();
    let browser_device = DeviceId::new();
    core.device_id = Some(browser_device);
    let request = json!({"command":"request_group_name_change","args":{"conversationId":conversation,"name":"Team"}}).to_string();

    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(
        projected["conversations"][0]["group"]["canChangeName"],
        false
    );
    assert_eq!(
        value(&core.dispatch(&request))["reason"],
        "link_unavailable"
    );

    value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false,"presence":{"state":"offline"}}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(
        projected["conversations"][0]["group"]["canChangeName"],
        false
    );
    assert_eq!(
        projected["conversations"][0]["group"]["nameChangeUnavailableReason"],
        "offline"
    );
    assert_eq!(
        value(&core.dispatch(&request))["reason"],
        "link_unavailable"
    );

    value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false,"presence":{"state":"connected","last_seen_age_seconds":12}}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(
        projected["conversations"][0]["group"]["canChangeName"],
        true
    );
    assert!(projected["conversations"][0]["group"]["nameChangeUnavailableReason"].is_null());

    let accepted = value(&core.dispatch(&request));
    assert_eq!(accepted["accepted"], true);
    let request_id = accepted["requestId"].as_str().unwrap();
    let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(
        projected["conversations"][0]["group"]["nameChange"]["requestId"],
        request_id
    );
    assert_eq!(
        projected["conversations"][0]["group"]["nameChange"]["name"],
        "Team"
    );

    value(
        &core.dispatch(
            r#"{"command":"_worker_apply_server_context","args":{"connection":"offline"}}"#,
        ),
    );
    let offline = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(offline["conversations"][0]["group"]["canChangeName"], false);
    assert_eq!(
        offline["conversations"][0]["group"]["nameChangeUnavailableReason"],
        "offline"
    );
    assert_eq!(
        value(&core.dispatch(&request))["reason"],
        "link_unavailable"
    );
    value(
        &core.dispatch(
            r#"{"command":"_worker_apply_server_context","args":{"connection":"error"}}"#,
        ),
    );
    let errored = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(errored["conversations"][0]["group"]["canChangeName"], false);
    assert_eq!(
        errored["conversations"][0]["group"]["nameChangeUnavailableReason"],
        "offline"
    );

    let sending: Value = serde_json::from_str(&core.dispatch(
        &json!({"command":"dismiss_group_name_change","args":{"requestId":request_id}}).to_string(),
    ))
    .unwrap();
    assert_eq!(sending["error"]["code"], "invalid-request");
}

#[test]
fn end_compose_intent_dispatch_returns_historyless_draft_to_origin() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let origin = core
        .client()
        .unwrap()
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "history".into(),
            provider_message_id: Some("intent-return".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let draft = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"keep","recipientIds":["+15555550102"],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));
    let invalid_begin: Value = serde_json::from_str(&core.dispatch(&json!({"command":"begin_compose_intent","args":{"conversationId":draft["conversationId"],"recipientIds":["+15555550102"]}}).to_string())).unwrap();
    assert_eq!(invalid_begin["error"]["code"], "invalid-request");
    for revision in ["01", "+1", "", "x", "18446744073709551616"] {
        let result: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":revision}}).to_string())).unwrap();
        assert_eq!(result["error"]["code"], "invalid-request");
    }
    let invalid_end: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"]}}).to_string())).unwrap();
    assert_eq!(invalid_end["error"]["code"], "invalid-request");
    let stale: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":"999","returnToConversationId":origin}}).to_string())).unwrap();
    assert_eq!(stale["error"]["code"], "stale-draft");
    assert_eq!(stale["error"]["currentRevision"], draft["revision"]);
    let returned = value(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"],"returnToConversationId":origin}}).to_string()));
    assert_eq!(returned["conversationId"], origin.to_string());
    assert_eq!(returned["text"], "keep");
    let moved: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"]}}).to_string())).unwrap();
    assert_eq!(moved["error"]["code"], "draft-moved");
    assert_eq!(moved["error"]["draftId"], returned["id"]);
    assert_eq!(moved["error"]["conversationId"], returned["conversationId"]);
    assert_eq!(moved["error"]["currentRevision"], returned["revision"]);
}

#[test]
fn discard_draft_is_dispatched_and_removes_an_empty_recipientless_row() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let draft = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));

    value(&core.dispatch(
            &json!({"command":"discard_draft","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"]}}).to_string(),
        ));
    assert!(
        value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn invalid_new_draft_input_does_not_allocate_a_recipientless_draft() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);

    let rejected: Value = serde_json::from_str(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":["not a phone"],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ))
        .unwrap();

    assert_eq!(rejected["error"]["code"], "invalid-recipient");
    assert!(
        value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn history_rows_are_never_recipientless_drafts() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
    let client = core.client().unwrap();
    let history = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("history-row".into()),
            imported: false,
        })
        .unwrap();
    let source = client.recipientless_compose_draft().unwrap();
    client
        .save_compose_draft(
            source.draft_id,
            source.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "draft".into(),
                recipients: vec!["+14155552671".into()],
                ..Default::default()
            },
        )
        .unwrap();

    let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    let row = snapshot["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == history.conversation_id.to_string())
        .unwrap();
    assert_eq!(row["recipientlessDraft"], false);
    assert_eq!(row["draftOnly"], false);
    assert_eq!(row["composeIntent"], true);
}

#[test]
fn snapshot_counts_are_exact_past_the_outbox_batch_cap() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
    test_support::settle_setup_capability(core.client().unwrap(), &profile, "passphrase");
    let conversation = ConversationId::new();
    for index in 0..1001 {
        core.client()
            .unwrap()
            .queue_send(
                OutgoingSms {
                    conversation_id: conversation,
                    recipients: vec!["+15555550100".into()],
                    body: format!("queued {index}"),
                },
                GatewayRoute::Carrier {
                    gateway_device_id: device,
                    subscription_id: "sim-1".into(),
                },
            )
            .unwrap();
    }
    core.client()
        .unwrap()
        .ingest_raw(b"not an envelope", Cursor(1))
        .unwrap();

    let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
    assert_eq!(snapshot["pendingCount"], 1001);
    assert_eq!(snapshot["quarantineCount"], 1);
    assert!(!snapshot.to_string().contains("not an envelope"));
}

#[test]
fn conversation_only_snapshot_projects_single_thread_parity_redirects_and_not_found() {
    use peppy_client_core::NetworkSeed;
    use peppy_client_core::NotificationCapture;
    use peppy_client_core::networks::payload::{
        NetworkAccountStatus, NetworkConversation, NetworkConversationKind, NetworkDirection,
        NetworkMessage, NetworkPlaceholder, network_conversation_id, network_message_id,
    };

    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let connector = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));

    let client = core.client().unwrap();
    let carrier_a = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550111".into(),
            body: "alpha".into(),
            provider_message_id: Some("conv-only-alpha".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let carrier_b = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550222".into(),
            body: "bravo".into(),
            provider_message_id: Some("conv-only-bravo".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    client.set_conversation_pinned(carrier_a, true).unwrap();
    let reply_draft = client.create_compose_draft(Some(carrier_a)).unwrap();
    client
        .save_compose_draft(
            reply_draft.draft_id,
            reply_draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "replying to alpha".into(),
                recipients: Vec::new(),
                attachment_ids: Vec::new(),
                route: None,
            },
        )
        .unwrap();
    let standalone_draft = client.create_compose_draft(None).unwrap();
    let standalone_draft = client
        .save_compose_draft(
            standalone_draft.draft_id,
            standalone_draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "brand new thread".into(),
                recipients: vec!["+15555550999".into()],
                attachment_ids: Vec::new(),
                route: None,
            },
        )
        .unwrap();

    // Seed a network conversation and account state.
    let net_conv = NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", "acct-1", "chat-conv-only"),
        network: "whatsapp".into(),
        account_id: "acct-1".into(),
        remote_ref: "chat-conv-only".into(),
        kind: NetworkConversationKind::Direct,
        title: "Alice WA".into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 50,
    };
    {
        let mut seed = NetworkSeed::register(client, connector, vec!["whatsapp".into()]).unwrap();
        seed.conversation(net_conv.clone()).unwrap();
        seed.account_state(
            "whatsapp",
            "acct-1",
            NetworkAccountStatus::Connected,
            "Primary WA",
        )
        .unwrap();
        for index in 1..=3 {
            seed.message(NetworkMessage {
                message_id: network_message_id(
                    "whatsapp",
                    "acct-1",
                    "chat-conv-only",
                    &format!("m{index}"),
                ),
                conversation_id: net_conv.conversation_id,
                conversation_ref: net_conv.remote_ref.clone(),
                network: "whatsapp".into(),
                account_id: "acct-1".into(),
                remote_id: format!("m{index}"),
                request_id: None,
                direction: NetworkDirection::Incoming,
                sender_ref: "alice".into(),
                sender_name: Some("Alice WA".into()),
                body: format!("network-{index}"),
                reply_to_remote_id: None,
                sent_at_ms: 50 + index,
                attachments: Vec::new(),
                placeholder: NetworkPlaceholder::None,
                imported: false,
            })
            .unwrap();
        }
    }

    // Seed a visible notification, a separate muted app filter, and a dismissal block.
    client
        .capture_notification(NotificationCapture {
            notification_key: "n-1".into(),
            instance: "inst-1".into(),
            package_name: "dev.fixture".into(),
            app_name: "Fixture".into(),
            title: "Notice title".into(),
            text: "Notice text".into(),
            category: None,
            posted_at: 100,
            dismissible: true,
            app_icon_png_base64: None,
            mark_read_supported: false,
        })
        .unwrap();
    client
        .set_app_muted(&device.to_string(), "dev.muted", "Muted", true)
        .unwrap();
    {
        let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute(
            "INSERT INTO notification_dismissal_statuses(device_id,blocked_reason,observed_at_ms,key_epoch,producer_sequence) VALUES(?,'other',100,1,1)",
            [device.to_string()],
        )
        .unwrap();
    }

    // Check `is_network_conversation` O(1) helper directly.
    assert!(is_network_conversation(client, &net_conv.conversation_id.to_string()).unwrap());
    assert!(!is_network_conversation(client, &carrier_a.to_string()).unwrap());
    assert!(
        !is_network_conversation(client, &standalone_draft.conversation_id.to_string()).unwrap()
    );
    assert!(!is_network_conversation(client, "not-a-uuid").unwrap());

    // Reject invalid `conversationOnly` types and missing/invalid `conversationId` when `conversationOnly: true`.
    for bad_args in [
        json!({"conversationId": carrier_a, "conversationOnly": "true"}),
        json!({"conversationOnly": true}),
        json!({"conversationId": "not-a-uuid", "conversationOnly": true}),
    ] {
        let err: Value = serde_json::from_str(
            &core.dispatch(&json!({"command":"snapshot","args":bad_args}).to_string()),
        )
        .unwrap();
        assert_eq!(err["ok"], false, "{err}");
        assert_eq!(err["error"]["code"], "invalid-request", "{err}");
    }

    // Parity check for carrier_a, net_conv, and standalone_draft between full snapshot and conversationOnly: true.
    for target_id in [
        carrier_a,
        carrier_b,
        net_conv.conversation_id,
        standalone_draft.conversation_id,
    ] {
        let full = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":target_id}}).to_string(),
        ));
        assert!(full["conversations"].as_array().unwrap().len() >= 4);
        assert!(!full["appFilters"].as_array().unwrap().is_empty());
        assert!(!full["notifications"].as_array().unwrap().is_empty());
        assert!(
            !full["notificationDismissalBlocks"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        let single = value(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":target_id,"conversationOnly":true}}).to_string(),
            ));
        let single_rows = single["conversations"].as_array().unwrap();
        assert_eq!(single_rows.len(), 1, "conversationOnly must project 1 row");
        let expected_row = full["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == target_id.to_string())
            .unwrap();
        assert_eq!(&single_rows[0], expected_row);
        if target_id == net_conv.conversation_id {
            let bodies: Vec<_> = single_rows[0]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["body"].as_str().unwrap())
                .collect();
            assert_eq!(bodies, ["network-1", "network-2", "network-3"]);
        }
        assert_eq!(single["activeConversationId"], full["activeConversationId"]);
        assert_eq!(single["draft"], full["draft"]);
        assert_eq!(single["encryption"], full["encryption"]);
        assert_eq!(single["connection"], full["connection"]);
        assert_eq!(single["rcsStatus"], full["rcsStatus"]);
        assert_eq!(single["notifications"], json!([]));
        assert_eq!(single["appFilters"], json!([]));
        assert_eq!(single["notificationDismissalBlocks"], json!([]));
    }

    // Redirects: merged carrier conversation, draft ghost merged into carrier, draft-to-draft redirect, and missing conversation.
    let merged_source = ConversationId::new();
    let ghost_draft = core
        .client()
        .unwrap()
        .create_compose_draft(None)
        .unwrap()
        .conversation_id;
    let redirected_draft_source = ConversationId::new();
    let dangling_source = ConversationId::new();
    {
        let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        for (from, to) in [
            (merged_source, carrier_a),
            (ghost_draft, carrier_a),
            (redirected_draft_source, standalone_draft.conversation_id),
            (dangling_source, ConversationId::new()),
        ] {
            db.execute(
                "INSERT INTO conversation_merges(source_id, target_id) VALUES(?, ?)",
                rusqlite::params![from.to_string(), to.to_string()],
            )
            .unwrap();
        }
    }

    for (from, expected_to) in [
        (merged_source, carrier_a),
        (ghost_draft, carrier_a),
        (redirected_draft_source, standalone_draft.conversation_id),
    ] {
        let redirected = value(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":from,"conversationOnly":true}}).to_string(),
            ));
        assert_eq!(redirected["conversations"].as_array().unwrap().len(), 1);
        assert_eq!(
            redirected["conversations"][0]["id"],
            expected_to.to_string()
        );
        assert_eq!(redirected["activeConversationId"], expected_to.to_string());
        assert_eq!(
            redirected["requestedRedirect"],
            json!({"from": from.to_string(), "to": expected_to.to_string()})
        );
    }

    for missing_id in [ConversationId::new(), dangling_source] {
        let not_found: Value = serde_json::from_str(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":missing_id,"conversationOnly":true}}).to_string(),
            ))
            .unwrap();
        assert_eq!(not_found["ok"], false, "{not_found}");
        assert_eq!(not_found["error"]["code"], "not-found", "{not_found}");
    }
}

#[test]
fn snapshot_falls_back_to_latest_page_when_history_from_message_id_anchor_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let mut core = BrowserCore::new(root.path().to_path_buf());
    open(&mut core, vault, device, [7; 32]);
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));

    let client = core.client().unwrap().clone();
    let conversation = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550333".into(),
            body: "msg-0".into(),
            provider_message_id: Some("anchor-fallback-0".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    for index in 1..55 {
        client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: "+15555550333".into(),
                body: format!("msg-{index}"),
                provider_message_id: Some(format!("anchor-fallback-{index}")),
                imported: false,
            })
            .unwrap();
    }
    let stale_anchor = MessageId::new();

    for conversation_only in [false, true] {
        let snapshot = value(
            &core.dispatch(
                &json!({
                    "command": "snapshot",
                    "args": {
                        "conversationId": conversation,
                        "historyFromMessageId": stale_anchor,
                        "conversationOnly": conversation_only,
                    }
                })
                .to_string(),
            ),
        );
        let row = snapshot["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == conversation.to_string())
            .unwrap();
        let messages = row["messages"].as_array().unwrap();
        assert_eq!(messages.len(), HISTORY_PAGE_SIZE);
        assert_eq!(row["hasOlderMessages"], true);
        assert_eq!(messages.last().unwrap()["body"], "msg-54");
    }

    let original = client.messages(conversation).unwrap();
    let anchor = original[10].payload.record.message_id;
    let mut scoped = |anchor: MessageId| {
        value(
            &core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":conversation,
                "historyFromMessageId":anchor,"conversationOnly":true}})
                .to_string(),
            ),
        )
    };
    let within_cap = scoped(anchor);
    let row = &within_cap["conversations"][0];
    assert_eq!(row["messages"][0]["id"], anchor.to_string());
    assert_eq!(row["hasOlderMessages"], true);

    for index in 55..=peppy_client_core::MAX_HISTORY_PAGE {
        client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: "+15555550333".into(),
                body: format!("msg-{index}"),
                provider_message_id: Some(format!("anchor-fallback-{index}")),
                imported: false,
            })
            .unwrap();
    }
    let over_cap = scoped(original[0].payload.record.message_id);
    let row = &over_cap["conversations"][0];
    assert_eq!(row["messages"].as_array().unwrap().len(), HISTORY_PAGE_SIZE);
    assert_eq!(row["hasOlderMessages"], true);
    assert_eq!(
        row["messages"].as_array().unwrap().last().unwrap()["body"],
        format!("msg-{}", peppy_client_core::MAX_HISTORY_PAGE)
    );
}
