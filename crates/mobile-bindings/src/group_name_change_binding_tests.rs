use super::*;

#[test]
fn refusal_conversions_round_trip() {
    use NativeGroupNameChangeRefusal as Native;
    use peppy_client_core::GroupNameChangeRefusal as Core;
    for (native, core) in [
        (Native::Expired, Core::Expired),
        (Native::GroupUnavailable, Core::GroupUnavailable),
        (Native::LinkUnavailable, Core::LinkUnavailable),
        (Native::Rejected, Core::Rejected),
        (Native::Busy, Core::Busy),
    ] {
        assert_eq!(group_name_change_refusal(native), core);
        assert_eq!(native_group_name_change_refusal(core), native);
    }
}

#[test]
fn job_conversion_preserves_ids_and_fields() {
    let request_id = uuid::Uuid::new_v4().to_string();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let job = native_group_name_change_job(peppy_client_core::GroupNameChangeJob {
        request_id: request_id.parse().unwrap(),
        conversation_id: conversation_id.parse().unwrap(),
        google_conversation_id: "google".into(),
        name: "Study Group".into(),
    });
    assert_eq!(
        job,
        NativeGroupNameChangeJob {
            request_id,
            conversation_id,
            google_conversation_id: "google".into(),
            name: "Study Group".into(),
        }
    );
}

#[test]
fn malformed_ids_are_rejected() {
    let client = NativeClient {
        client: Mutex::new(None),
    };
    assert!(matches!(
        client.set_conversation_nickname("bad".into(), Some("Mom".into())),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        client.begin_group_name_change_attempt("bad".into()),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        client.record_group_name_change_outcome(
            "bad".into(),
            NativeGroupNameChangeOutcome::Unknown,
            None
        ),
        Err(MobileBindingsError::InvalidRequest)
    ));
}

#[test]
fn group_name_change_methods_round_trip_through_native_client() {
    let path = std::env::temp_dir().join(format!(
        "peppy-binding-group-name-{}.db",
        uuid::Uuid::new_v4()
    ));
    let vault = uuid::Uuid::new_v4().to_string();
    let device = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault.clone(), "test passphrase".into()).unwrap();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: vault,
        device_id: device,
        database_key: vec![7; 32],
    })
    .unwrap();
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();
    let captured = client
        .capture_incoming(NativeIncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "hello".into(),
            provider_message_id: Some("group-name-change-1".into()),
            imported: false,
        })
        .unwrap();
    let conversation = captured.conversation_id;

    assert!(matches!(
        client.set_conversation_nickname("bad".into(), Some("Mom".into())),
        Err(MobileBindingsError::InvalidRequest)
    ));
    client
        .set_conversation_nickname(conversation.clone(), Some("Mom".into()))
        .unwrap();
    client
        .set_conversation_nickname(conversation, None)
        .unwrap();
    client.publish_group_name_change_capability(true).unwrap();
    assert!(client.pending_group_name_change_jobs().unwrap().is_empty());

    let request = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        client
            .begin_group_name_change_attempt(request.clone())
            .unwrap(),
        NativeGroupNameChangeAttemptDecision::NotPending
    );
    client
        .record_group_name_change_outcome(
            request,
            NativeGroupNameChangeOutcome::NotDone,
            Some(NativeGroupNameChangeRefusal::Busy),
        )
        .unwrap();
    client
        .settle_interrupted_group_name_change_attempts()
        .unwrap();
    client.dispose().unwrap();
    drop(client);
    let _ = std::fs::remove_file(path);
}
