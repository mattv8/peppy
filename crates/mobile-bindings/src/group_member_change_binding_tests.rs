use super::*;

#[test]
fn refusal_conversions_round_trip() {
    use NativeGroupMemberChangeRefusal as Native;
    use peppy_client_core::GroupMemberChangeRefusal as Core;
    for (native, core) in [
        (Native::Expired, Core::Expired),
        (Native::MembersChanged, Core::MembersChanged),
        (Native::AlreadyMember, Core::AlreadyMember),
        (Native::NotMember, Core::NotMember),
        (Native::GroupUnavailable, Core::GroupUnavailable),
        (Native::LinkUnavailable, Core::LinkUnavailable),
        (Native::Rejected, Core::Rejected),
        (Native::Busy, Core::Busy),
    ] {
        assert_eq!(group_member_change_refusal(native), core);
        assert_eq!(native_group_member_change_refusal(core), native);
    }
}

#[test]
fn job_conversion_preserves_ids_and_fields() {
    let request_id = uuid::Uuid::new_v4().to_string();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    for (action, expected) in [
        (
            peppy_client_core::GroupMemberChangeAction::Add,
            NativeGroupMemberChangeAction::Add,
        ),
        (
            peppy_client_core::GroupMemberChangeAction::Remove,
            NativeGroupMemberChangeAction::Remove,
        ),
    ] {
        let job = native_group_member_change_job(peppy_client_core::GroupMemberChangeJob {
            request_id: request_id.parse().unwrap(),
            conversation_id: conversation_id.parse().unwrap(),
            google_conversation_id: "google".into(),
            action,
            member: "+12025550104".into(),
            member_digest: "digest".into(),
        });
        assert_eq!(
            job,
            NativeGroupMemberChangeJob {
                request_id: request_id.clone(),
                conversation_id: conversation_id.clone(),
                google_conversation_id: "google".into(),
                action: expected,
                member: "+12025550104".into(),
                member_digest: "digest".into(),
            }
        );
    }
}

#[test]
fn malformed_request_ids_are_rejected() {
    let client = NativeClient {
        client: Mutex::new(None),
    };
    assert!(matches!(
        client.begin_group_member_change_attempt("bad".into()),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        client.record_group_member_change_outcome(
            "bad".into(),
            NativeGroupMemberChangeOutcome::Unknown,
            None
        ),
        Err(MobileBindingsError::InvalidRequest)
    ));
}

#[test]
fn refresh_fence_methods_reject_closed_client() {
    let client = NativeClient {
        client: Mutex::new(None),
    };
    assert!(matches!(
        client.begin_group_member_change_refresh(),
        Err(MobileBindingsError::Closed)
    ));
    assert!(matches!(
        client.release_group_member_change_fences(u64::MAX, "token".into()),
        Err(MobileBindingsError::Closed)
    ));
}

#[test]
fn outcomes_and_refresh_fences_reach_core() {
    let path =
        std::env::temp_dir().join(format!("peppy-binding-group-{}.db", uuid::Uuid::new_v4()));
    let vault = uuid::Uuid::new_v4().to_string();
    let device = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault.clone(), "test passphrase".into()).unwrap();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: vault,
        device_id: device.clone(),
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
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(&format!("PRAGMA key = \"x'{}'\";", "07".repeat(32)))
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let conversation = uuid::Uuid::new_v4().to_string();
    db.execute("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES(?1,1,1,1)", [&device]).unwrap();
    db.execute("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES(?1,'google',?2,'live',1,'digest',0,'snapshot',0,0)", rusqlite::params![conversation, device]).unwrap();
    for address in ["+15551230001", "+15551230002"] {
        db.execute("INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?1,?2)", rusqlite::params![conversation, address]).unwrap();
    }
    for (outcome, reason, state, stored_reason) in [
        (NativeGroupMemberChangeOutcome::Done, None, "done", None),
        (
            NativeGroupMemberChangeOutcome::NotDone,
            Some(NativeGroupMemberChangeRefusal::AlreadyMember),
            "not_done",
            Some("already_member"),
        ),
        (
            NativeGroupMemberChangeOutcome::Unknown,
            None,
            "unknown",
            None,
        ),
    ] {
        let request = uuid::Uuid::new_v4().to_string();
        let requester = uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES(?1,?2,?3,'add','+15551230003',1,?4,?5,1,'sending',?4,0,1)", rusqlite::params![request, conversation, device, now, requester]).unwrap();
        assert!(matches!(
            client
                .begin_group_member_change_attempt(request.clone())
                .unwrap(),
            NativeGroupMemberChangeAttemptDecision::Proceed { .. }
        ));
        let stale = client.begin_group_member_change_refresh().unwrap();
        client
            .record_group_member_change_outcome(request.clone(), outcome, reason)
            .unwrap();
        let actual: (String, Option<String>) = db
            .query_row(
                "SELECT state,refusal FROM group_member_change_requests WHERE request_id=?1",
                [&request],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(actual, (state.to_owned(), stored_reason.map(str::to_owned)));
        if state != "not_done" {
            let fresh = client.begin_group_member_change_refresh().unwrap();
            assert_eq!(
                client
                    .release_group_member_change_fences(stale, "snapshot".into())
                    .unwrap(),
                0
            );
            assert_eq!(
                client
                    .release_group_member_change_fences(fresh, "wrong".into())
                    .unwrap(),
                0
            );
            assert_eq!(
                client
                    .release_group_member_change_fences(fresh, "snapshot".into())
                    .unwrap(),
                1
            );
        }
    }
    drop(db);
    client.dispose().unwrap();
    drop(client);
    let _ = std::fs::remove_file(path);
}
