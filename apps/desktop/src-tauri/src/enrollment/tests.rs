use super::*;
use crate::secure_store::{MemoryStore, SecretStore};
use crate::tests::gateway;
use axum::{http::StatusCode, routing::get, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use peppy_hosted_api::enrollment::{
    ClaimInstanceRequest, ClaimInstanceResponse, ClaimInvitationRequest, CreateInvitationRequest,
    EnrollmentTranscript, InstanceSession, InvitationClaim,
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

const ORIGIN: &str = "https://community.example";
const OTHER_ORIGIN: &str = "https://other.example";
const RECOVERY_SECRET: &str = "alpha bravo charlie delta echo foxtrot";

#[test]
fn cancelled_hosted_owner_provisioning_does_not_mark_owner_ready() {
    let controller = unclaimed_controller();
    let mut controller = controller.lock().unwrap();
    controller.ready = false;
    controller.owner = false;
    owner::apply_hosted_owner_outcome(
        &mut controller,
        crate::hosted::ProvisionOutcome::Cancelled,
        None,
    );
    assert!(!controller.ready);
    assert!(!controller.owner);
    owner::apply_hosted_owner_outcome(
        &mut controller,
        crate::hosted::ProvisionOutcome::Completed,
        None,
    );
    assert!(controller.ready);
    assert!(controller.owner);
    assert_eq!(controller.has_gateway, None);
}

#[tokio::test]
async fn loopback_hosted_discovery_uses_the_hosted_endpoint() {
    let router = Router::new().route(
        enrollment::routes::HOSTED_ENROLLMENT_CONFIG,
        get(|| async {
            (
                StatusCode::OK,
                r#"{"mode":"hosted","claimed":true,"setup_required":false,"password_auth":false,"qr_pairing":false,"shared_secret_pairing":false}"#,
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let result = discover_instance(origin.clone(), &origin).await;
    server.abort();
    assert_eq!(result.unwrap().mode, DeploymentMode::Hosted);
}

struct CountingStore {
    reads: AtomicUsize,
}

impl SecretStore for CountingStore {
    fn get(&self, _account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }

    fn set(&self, _account: &str, _secret: &[u8]) -> BridgeResult<()> {
        Ok(())
    }
}

struct FailingStore;

impl SecretStore for FailingStore {
    fn get(&self, _account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        Err(BridgeError::new("secure-store-unavailable", "unavailable"))
    }

    fn set(&self, _account: &str, _secret: &[u8]) -> BridgeResult<()> {
        Err(BridgeError::new("secure-store-unavailable", "unavailable"))
    }
}

#[derive(Default)]
struct RecordingStore {
    values: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    writes: Mutex<Vec<String>>,
}

impl SecretStore for RecordingStore {
    fn get(&self, account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        Ok(self
            .values
            .lock()
            .unwrap()
            .get(account)
            .cloned()
            .map(Zeroizing::new))
    }

    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
        self.writes.lock().unwrap().push(account.into());
        self.values
            .lock()
            .unwrap()
            .insert(account.into(), secret.into());
        Ok(())
    }
}

/// Fails only the first write of the owner recovery phrase, then behaves like `RecordingStore`.
#[derive(Default)]
struct FailFirstOwnerSecretWrite {
    inner: RecordingStore,
    failed: AtomicBool,
}

impl SecretStore for FailFirstOwnerSecretWrite {
    fn get(&self, account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.inner.get(account)
    }

    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
        if account == owner_secret_key(ORIGIN) && !self.failed.swap(true, Ordering::SeqCst) {
            return Err(BridgeError::new("secure-store-unavailable", "unavailable"));
        }
        self.inner.set(account, secret)
    }
}

fn active_binding() -> crate::credentials::Binding {
    crate::credentials::Binding {
        origin: ORIGIN.into(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
    }
}

fn state_with_active_binding(
    root: &tempfile::TempDir,
    store: Arc<dyn SecretStore>,
    binding: &crate::credentials::Binding,
) -> AppState {
    let state = AppState::new(root.path().to_path_buf(), store, crate::tests::noop());
    state
        .update_config(|config| {
            config.origin = Some(binding.origin.clone());
            config.remember(binding);
            config.active = Some(binding.clone());
        })
        .unwrap();
    state
}

fn unclaimed_controller() -> Mutex<Controller> {
    Mutex::new(Controller {
        origin: Some(ORIGIN.into()),
        info: Some(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: false,
            setup_required: true,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        }),
        client: Some(
            EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap(),
        ),
        ..Controller::default()
    })
}

fn pending_owner_controller(store: &MemoryStore) -> Mutex<Controller> {
    let controller = unclaimed_controller();
    let checkpoint = {
        let mut guard = controller.lock().unwrap();
        let client = guard.client.as_mut().unwrap();
        client
            .create_owner_request(
                "setup-token".into(),
                "admin".into(),
                "password long enough".into(),
                RECOVERY_SECRET.into(),
            )
            .unwrap();
        let checkpoint = client.checkpoint().unwrap();
        guard.owner_resume = true;
        checkpoint
    };
    store
        .set(&owner_checkpoint_key(ORIGIN), &checkpoint)
        .unwrap();
    controller
}

fn claim_response(request: &str, replayed: bool) -> String {
    let request: ClaimInstanceRequest = serde_json::from_str(request).unwrap();
    let profile: peppy_crypto::KeyProfile =
        serde_json::from_value(request.material.profile).unwrap();
    serde_json::to_string(&ClaimInstanceResponse {
        vault_id: profile.vault_id,
        device_id: request.device.device_id,
        replayed,
        session: InstanceSession {
            session_token: Some("session".into()),
            csrf_token: None,
            expires_in_seconds: 60,
        },
    })
    .unwrap()
}

fn prompt(purpose: PassphrasePurpose) -> BridgeResult<Option<Zeroizing<String>>> {
    let value = match purpose {
        PassphrasePurpose::SetupToken => "setup-token",
        PassphrasePurpose::AdminPasswordCreate | PassphrasePurpose::AdminPasswordConfirm => {
            "password long enough"
        }
        PassphrasePurpose::Unlock => RECOVERY_SECRET,
        _ => panic!("unexpected prompt: {purpose:?}"),
    };
    Ok(Some(Zeroizing::new(value.into())))
}

#[tokio::test]
async fn open_setup_skips_the_native_setup_token_prompt_and_uses_an_empty_token() {
    let controller = unclaimed_controller();
    controller
        .lock()
        .unwrap()
        .info
        .as_mut()
        .unwrap()
        .setup_required = false;
    let store = MemoryStore::default();
    let prompted = Arc::new(Mutex::new(Vec::new()));
    let prompted_by_test = prompted.clone();
    let request = Arc::new(Mutex::new(None));
    let request_by_test = request.clone();

    assert_eq!(
        create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            move |purpose| {
                prompted_by_test.lock().unwrap().push(purpose);
                std::future::ready(prompt(purpose))
            },
            || Zeroizing::new(RECOVERY_SECRET.into()),
            move |_, serialized| {
                *request_by_test.lock().unwrap() = Some(serialized.clone());
                std::future::ready(Ok(claim_response(&serialized, false)))
            },
            |_, _, _| std::future::ready(Ok(())),
        )
        .await
        .unwrap(),
        OwnerCreation::Activated { superseded: false }
    );

    assert_eq!(
        *prompted.lock().unwrap(),
        vec![
            PassphrasePurpose::AdminPasswordCreate,
            PassphrasePurpose::AdminPasswordConfirm,
        ]
    );
    let request: ClaimInstanceRequest =
        serde_json::from_str(request.lock().unwrap().as_ref().unwrap()).unwrap();
    assert!(request.setup_token.is_empty());
}

#[tokio::test]
async fn invalid_admin_password_lengths_stop_before_generating_or_persisting_owner_material() {
    for password in [
        String::new(),
        "a".repeat(11),
        "é".repeat(5) + "a",
        "a".repeat(1025),
    ] {
        let controller = unclaimed_controller();
        let store = MemoryStore::default();
        let prompted = Arc::new(Mutex::new(Vec::new()));
        let prompted_by_test = prompted.clone();

        let error = create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            move |purpose| {
                prompted_by_test.lock().unwrap().push(purpose);
                let value = match purpose {
                    PassphrasePurpose::SetupToken => "setup-token",
                    PassphrasePurpose::AdminPasswordCreate => &password,
                    _ => panic!("invalid password must stop before another prompt"),
                };
                std::future::ready(Ok(Some(Zeroizing::new(value.into()))))
            },
            || panic!("invalid password must not generate a secret"),
            |_, _| async move {
                panic!("invalid password must not post a claim");
                #[allow(unreachable_code)]
                Ok(String::new())
            },
            |_, _, _| async move {
                panic!("invalid password must not activate an identity");
                #[allow(unreachable_code)]
                Ok(())
            },
        )
        .await
        .unwrap_err();

        assert_eq!(error.code, "admin-password-length");
        assert!(store.get(&owner_checkpoint_key(ORIGIN)).unwrap().is_none());
        assert_eq!(
            *prompted.lock().unwrap(),
            vec![
                PassphrasePurpose::SetupToken,
                PassphrasePurpose::AdminPasswordCreate,
            ]
        );
        assert!(!controller
            .lock()
            .unwrap()
            .client
            .as_ref()
            .unwrap()
            .has_prepared_owner_material());
    }
}

#[tokio::test]
async fn invalid_replacement_password_stops_before_confirmation_or_owner_mutation() {
    let controller = unclaimed_controller();
    let store = MemoryStore::default();
    let prompted = Arc::new(Mutex::new(Vec::new()));
    let prompted_by_test = prompted.clone();
    let responses = Arc::new(Mutex::new(vec![
        "setup-token",
        "first password long enough",
        "different password long enough",
        "short",
    ]));
    let responses_by_test = responses.clone();

    let error = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        move |purpose| {
            prompted_by_test.lock().unwrap().push(purpose);
            let value = responses_by_test.lock().unwrap().remove(0);
            std::future::ready(Ok(Some(Zeroizing::new(value.into()))))
        },
        || panic!("an invalid replacement password must not generate a secret"),
        |_, _| async move {
            panic!("an invalid replacement password must not post a claim");
            #[allow(unreachable_code)]
            Ok(String::new())
        },
        |_, _, _| async move {
            panic!("an invalid replacement password must not activate an identity");
            #[allow(unreachable_code)]
            Ok(())
        },
    )
    .await
    .unwrap_err();

    assert_eq!(error.code, "admin-password-length");
    assert_eq!(
        *prompted.lock().unwrap(),
        vec![
            PassphrasePurpose::SetupToken,
            PassphrasePurpose::AdminPasswordCreate,
            PassphrasePurpose::AdminPasswordConfirm,
            PassphrasePurpose::AdminPasswordMismatch,
        ]
    );
    assert!(store.get(&owner_checkpoint_key(ORIGIN)).unwrap().is_none());
    assert!(!controller
        .lock()
        .unwrap()
        .client
        .as_ref()
        .unwrap()
        .has_prepared_owner_material());
}

#[tokio::test]
async fn owner_password_mismatch_recollects_and_confirms_before_creating_material() {
    let controller = unclaimed_controller();
    let store = MemoryStore::default();
    let prompted = Arc::new(Mutex::new(Vec::new()));
    let prompted_by_test = prompted.clone();
    let responses = Arc::new(Mutex::new(vec![
        Some("setup-token"),
        Some("first password long enough"),
        Some("different password long enough"),
        Some("correct password long enough"),
        Some("correct password long enough"),
    ]));
    let responses_by_test = responses.clone();

    assert_eq!(
        create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            move |purpose| {
                prompted_by_test.lock().unwrap().push(purpose);
                let value = responses_by_test.lock().unwrap().remove(0);
                std::future::ready(Ok(value.map(|value| Zeroizing::new(value.into()))))
            },
            || Zeroizing::new(RECOVERY_SECRET.into()),
            |_, request| std::future::ready(Ok(claim_response(&request, false))),
            |_, _, _| std::future::ready(Ok(())),
        )
        .await
        .unwrap(),
        OwnerCreation::Activated { superseded: false }
    );

    assert_eq!(
        *prompted.lock().unwrap(),
        vec![
            PassphrasePurpose::SetupToken,
            PassphrasePurpose::AdminPasswordCreate,
            PassphrasePurpose::AdminPasswordConfirm,
            PassphrasePurpose::AdminPasswordMismatch,
            PassphrasePurpose::AdminPasswordConfirm,
        ]
    );
}

#[tokio::test]
async fn cancelled_mismatch_cannot_create_owner_material() {
    let controller = unclaimed_controller();
    let store = MemoryStore::default();
    let responses = Arc::new(Mutex::new(vec![
        Some("setup-token"),
        Some("first password long enough"),
        Some("different password long enough"),
        None,
    ]));
    let responses_by_test = responses.clone();

    assert_eq!(
        create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            move |_| {
                let value = responses_by_test.lock().unwrap().remove(0);
                std::future::ready(Ok(value.map(|value| Zeroizing::new(value.into()))))
            },
            || panic!("a cancelled password confirmation must not generate a secret"),
            |_, _| async move {
                panic!("a cancelled password confirmation must not post a claim");
                #[allow(unreachable_code)]
                Ok(String::new())
            },
            |_, _, _| async move {
                panic!("a cancelled password confirmation must not activate an identity");
                #[allow(unreachable_code)]
                Ok(())
            },
        )
        .await
        .unwrap(),
        OwnerCreation::Cancelled
    );

    assert!(store.get(&owner_checkpoint_key(ORIGIN)).unwrap().is_none());
    assert!(!controller
        .lock()
        .unwrap()
        .client
        .as_ref()
        .unwrap()
        .has_prepared_owner_material());
}

#[tokio::test]
async fn staleoperation_while_confirming_a_new_password_stops_before_secret_generation() {
    let controller = Arc::new(unclaimed_controller());
    let store = MemoryStore::default();
    let prompt_controller = controller.clone();
    let posts = Arc::new(Mutex::new(0));
    let posts_by_test = posts.clone();

    assert_eq!(
        create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            move |purpose| {
                if purpose == PassphrasePurpose::AdminPasswordConfirm {
                    cancel_owner_operation(&prompt_controller).unwrap();
                }
                std::future::ready(prompt(purpose))
            },
            || panic!("a stale confirmation must not generate a secret"),
            move |_, _| {
                *posts_by_test.lock().unwrap() += 1;
                std::future::ready(Ok(String::new()))
            },
            |_, _, _| async move {
                panic!("a stale confirmation must not activate an identity");
                #[allow(unreachable_code)]
                Ok(())
            },
        )
        .await
        .unwrap(),
        OwnerCreation::Cancelled
    );

    assert_eq!(*posts.lock().unwrap(), 0);
    assert!(store.get(&owner_checkpoint_key(ORIGIN)).unwrap().is_none());
    let controller = controller.lock().unwrap();
    assert!(!controller.ready);
    assert!(!controller
        .client
        .as_ref()
        .unwrap()
        .has_prepared_owner_material());
}

#[tokio::test]
async fn fresh_owner_creation_accepts_byte_length_boundaries_without_reprompting_for_a_secret() {
    for password in ["a".repeat(12), "é".repeat(6), "a".repeat(1024)] {
        let controller = unclaimed_controller();
        let store = MemoryStore::default();
        let prompted = Arc::new(Mutex::new(Vec::new()));
        let seen = prompted.clone();

        assert_eq!(
            create_owner_core(
                &controller,
                &store,
                None,
                String::new(),
                move |purpose| {
                    seen.lock().unwrap().push(purpose);
                    let value = match purpose {
                        PassphrasePurpose::SetupToken => "setup-token",
                        PassphrasePurpose::AdminPasswordCreate
                        | PassphrasePurpose::AdminPasswordConfirm => &password,
                        _ => panic!("fresh owner creation must not re-prompt for a secret"),
                    };
                    std::future::ready(Ok(Some(Zeroizing::new(value.into()))))
                },
                || Zeroizing::new(RECOVERY_SECRET.into()),
                |_, request| std::future::ready(Ok(claim_response(&request, false))),
                |_, _, _| std::future::ready(Ok(())),
            )
            .await
            .unwrap(),
            OwnerCreation::Activated { superseded: false }
        );

        assert_eq!(
            *prompted.lock().unwrap(),
            vec![
                PassphrasePurpose::SetupToken,
                PassphrasePurpose::AdminPasswordCreate,
                PassphrasePurpose::AdminPasswordConfirm,
            ]
        );
    }
}

#[tokio::test]
async fn fresh_owner_writes_its_pending_secret_before_the_resume_checkpoint() {
    let controller = unclaimed_controller();
    let store = RecordingStore::default();

    create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || Zeroizing::new(RECOVERY_SECRET.into()),
        |_, request| std::future::ready(Ok(claim_response(&request, false))),
        |_, _, _| std::future::ready(Ok(())),
    )
    .await
    .unwrap();

    let writes = store.writes.lock().unwrap();
    let secret = writes
        .iter()
        .position(|key| key == &owner_secret_key(ORIGIN))
        .unwrap();
    let checkpoint = writes
        .iter()
        .position(|key| key == &owner_checkpoint_key(ORIGIN))
        .unwrap();
    assert!(secret < checkpoint);
}

#[tokio::test]
async fn failed_owner_secret_write_retries_the_same_phrase_before_checkpoint_and_post() {
    let controller = unclaimed_controller();
    let store = FailFirstOwnerSecretWrite::default();
    let posts = Arc::new(Mutex::new(0));
    let first_posts = posts.clone();

    let error = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || Zeroizing::new(RECOVERY_SECRET.into()),
        move |_, _| {
            *first_posts.lock().unwrap() += 1;
            std::future::ready(Ok(String::new()))
        },
        |_, _, _| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code, "secure-store-unavailable");
    assert_eq!(*posts.lock().unwrap(), 0);
    assert!(store
        .inner
        .values
        .lock()
        .unwrap()
        .get(&owner_checkpoint_key(ORIGIN))
        .is_none());

    let phrase_at_post = Arc::new(Mutex::new(None::<Vec<u8>>));
    let seen = phrase_at_post.clone();
    let outcome = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || panic!("the retry must reuse the phrase whose first write failed"),
        |_, request| {
            *seen.lock().unwrap() = store
                .get(&owner_secret_key(ORIGIN))
                .unwrap()
                .map(|value| value.to_vec());
            std::future::ready(Ok(claim_response(&request, false)))
        },
        |_, _, _| std::future::ready(Ok(())),
    )
    .await
    .unwrap();

    assert_eq!(outcome, OwnerCreation::Activated { superseded: false });
    assert_eq!(
        phrase_at_post.lock().unwrap().as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
}

#[tokio::test]
async fn wrong_resumed_phrase_is_never_persisted_before_the_pending_owner_match() {
    let store = RecordingStore::default();
    let mut pending =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    pending
        .create_owner_request(
            "setup-token".into(),
            "admin".into(),
            "password long enough".into(),
            RECOVERY_SECRET.into(),
        )
        .unwrap();
    store
        .set(
            &owner_checkpoint_key(ORIGIN),
            &pending.checkpoint().unwrap(),
        )
        .unwrap();
    let controller = unclaimed_controller();
    {
        let mut controller = controller.lock().unwrap();
        controller.client = restore_pending_owner(&store, ORIGIN).unwrap();
        controller.owner_resume = true;
    }
    let posts = Arc::new(Mutex::new(0));
    let posts_seen = posts.clone();

    let error = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| {
            std::future::ready(match purpose {
                PassphrasePurpose::ResumeOwnerSecret => Ok(Some(Zeroizing::new(
                    "wrong secret with enough separate words".into(),
                ))),
                _ => prompt(purpose),
            })
        },
        || panic!("resume must prompt instead of generating"),
        move |_, _| {
            *posts_seen.lock().unwrap() += 1;
            std::future::ready(Ok(String::new()))
        },
        |_, _, _| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code, "wrong-passphrase");
    assert_eq!(*posts.lock().unwrap(), 0);
    assert!(store
        .writes
        .lock()
        .unwrap()
        .iter()
        .all(|account| account != &owner_secret_key(ORIGIN)));
}

#[tokio::test]
async fn lost_response_retry_reusesoperation_device_and_credential_metadata() {
    let controller = unclaimed_controller();
    let store = MemoryStore::default();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let accepted_claim = Arc::new(Mutex::new(None::<String>));

    let first_requests = requests.clone();
    let first_accepted_claim = accepted_claim.clone();
    let first = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || Zeroizing::new(RECOVERY_SECRET.into()),
        move |_, request| {
            first_requests.lock().unwrap().push(request.clone());
            let _server_response = claim_response(&request, false);
            *first_accepted_claim.lock().unwrap() = Some(request);
            std::future::ready(Err(BridgeError::new("offline", "response lost")))
        },
        |_, _, _| std::future::ready(Ok(())),
    )
    .await;
    assert_eq!(first.unwrap_err().code, "offline");
    let protected_checkpoint = store
        .get(&owner_checkpoint_key(ORIGIN))
        .unwrap()
        .filter(|value| !value.is_empty())
        .expect("the pending client is protected before the claim POST");
    assert!(
        !protected_checkpoint
            .windows(RECOVERY_SECRET.len())
            .any(|window| window == RECOVERY_SECRET.as_bytes()),
        "the recovery secret is never serialized into the checkpoint",
    );

    let second_requests = requests.clone();
    let second_accepted_claim = accepted_claim.clone();
    let activated = Arc::new(Mutex::new(None));
    let activated_result = activated.clone();
    assert_eq!(
        create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            |purpose| std::future::ready(prompt(purpose)),
            || panic!("an immediate retry must retain the generated secret"),
            move |_, request| {
                second_requests.lock().unwrap().push(request.clone());
                assert_eq!(
                    second_accepted_claim.lock().unwrap().as_deref(),
                    Some(request.as_str()),
                    "the server only replays an exactly matching first claim",
                );
                std::future::ready(Ok(claim_response(&request, true)))
            },
            move |identity, _, expected_binding| {
                *activated_result.lock().unwrap() = Some((
                    identity.metadata().vault_id,
                    identity.metadata().device_id,
                    identity.device_credential_for_native_secure_store(),
                    expected_binding,
                ));
                std::future::ready(Ok(()))
            },
        )
        .await
        .unwrap(),
        OwnerCreation::Activated { superseded: false }
    );

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let first: ClaimInstanceRequest = serde_json::from_str(&requests[0]).unwrap();
    let second: ClaimInstanceRequest = serde_json::from_str(&requests[1]).unwrap();
    assert_eq!(first.operation_id, second.operation_id);
    assert_eq!(first.device, second.device);
    assert_eq!(first.credential_digest, second.credential_digest);
    assert_eq!(
        serde_json::to_value(&first.material).unwrap(),
        serde_json::to_value(&second.material).unwrap()
    );
    let activated = activated.lock().unwrap();
    let activated = activated.as_ref().unwrap();
    assert_eq!(
        activated.0,
        serde_json::from_value::<peppy_crypto::KeyProfile>(first.material.profile)
            .unwrap()
            .vault_id
    );
    assert_eq!(activated.1, first.device.device_id);
    assert_eq!(activated.2.len(), 96);
    assert!(activated.3.is_none());
    assert_eq!(
        store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .unwrap()
            .as_slice(),
        b""
    );
}

#[tokio::test]
async fn resumed_wrong_secret_never_posts_or_replaces_the_pending_owner() {
    let store = MemoryStore::default();
    let mut pending =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    let original: ClaimInstanceRequest = serde_json::from_str(
        &pending
            .create_owner_request(
                "setup-token".into(),
                "admin".into(),
                "password long enough".into(),
                RECOVERY_SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    store
        .set(
            &owner_checkpoint_key(ORIGIN),
            &pending.checkpoint().unwrap(),
        )
        .unwrap();
    let controller = Mutex::new(Controller {
        client: restore_pending_owner(&store, ORIGIN).unwrap(),
        origin: Some(ORIGIN.into()),
        info: Some(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: false,
            setup_required: true,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        }),
        owner_resume: true,
        ..Controller::default()
    });
    let posts = Arc::new(Mutex::new(0));
    let posts_seen = posts.clone();

    let error = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| {
            std::future::ready(match purpose {
                PassphrasePurpose::ResumeOwnerSecret => Ok(Some(Zeroizing::new(
                    "wrong secret with enough separate words".into(),
                ))),
                _ => prompt(purpose),
            })
        },
        || panic!("resume must prompt instead of generating"),
        move |_, _| {
            *posts_seen.lock().unwrap() += 1;
            std::future::ready(Ok(String::new()))
        },
        |_, _, _| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code, "wrong-passphrase");
    assert_eq!(*posts.lock().unwrap(), 0);
    let mut restored = restore_pending_owner(&store, ORIGIN).unwrap().unwrap();
    let retried: ClaimInstanceRequest = serde_json::from_str(
        &restored
            .create_owner_request(
                "setup-token".into(),
                "admin".into(),
                "password long enough".into(),
                RECOVERY_SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retried.operation_id, original.operation_id);
    assert_eq!(retried.device, original.device);
    assert_eq!(retried.credential_digest, original.credential_digest);
}

#[tokio::test]
async fn resumed_owner_creation_requests_the_earlier_owner_secret() {
    let store = MemoryStore::default();
    let controller = unclaimed_controller();
    controller.lock().unwrap().owner_resume = true;
    let prompted = Arc::new(Mutex::new(Vec::new()));
    let seen = prompted.clone();

    let _ = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        move |purpose| {
            seen.lock().unwrap().push(purpose);
            std::future::ready(match purpose {
                PassphrasePurpose::ResumeOwnerSecret => Ok(None),
                _ => prompt(purpose),
            })
        },
        || panic!("resuming must not generate a secret"),
        |_, _| std::future::ready(Ok(String::new())),
        |_, _, _| std::future::ready(Ok(())),
    )
    .await
    .unwrap();

    assert_eq!(
        *prompted.lock().unwrap(),
        vec![
            PassphrasePurpose::SetupToken,
            PassphrasePurpose::AdminPasswordCreate,
            PassphrasePurpose::AdminPasswordConfirm,
            PassphrasePurpose::ResumeOwnerSecret,
        ]
    );
}

#[tokio::test]
async fn start_over_replaces_an_unclaimed_pending_owner_and_tombstones_its_checkpoint() {
    let store = MemoryStore::default();
    let controller = pending_owner_controller(&store);
    store
        .set(&owner_secret_key(ORIGIN), RECOVERY_SECRET.as_bytes())
        .unwrap();
    let view = start_over_core(&controller, &store, |_| async {
        Ok(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: false,
            setup_required: true,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        })
    })
    .await
    .unwrap();

    assert_eq!(view.stage, "setup");
    assert!(!view.owner_resume_pending);
    assert_eq!(
        store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .unwrap()
            .as_slice(),
        b""
    );
    assert_eq!(
        store
            .get(&owner_secret_key(ORIGIN))
            .unwrap()
            .unwrap()
            .as_slice(),
        b""
    );
    let guard = controller.lock().unwrap();
    assert!(!guard.owner_resume);
    assert!(!guard
        .client
        .as_ref()
        .unwrap()
        .is_pending_owner_creation_for_origin(ORIGIN));
}

#[tokio::test]
async fn start_over_keeps_checkpoint_when_server_is_claimed_or_fetch_fails() {
    for result in [
        Err(BridgeError::new("offline", "offline")),
        Ok(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: true,
            setup_required: true,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        }),
    ] {
        let store = MemoryStore::default();
        let controller = pending_owner_controller(&store);
        let error = match start_over_core(&controller, &store, |_| std::future::ready(result)).await
        {
            Err(error) => error,
            Ok(_) => panic!("start over should reject this response"),
        };
        assert!(matches!(error.code, "offline" | "instance_already_claimed"));
        assert!(store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .is_some_and(|value| !value.is_empty()));
    }
}

#[tokio::test]
async fn start_over_leaves_non_pending_or_staleoperations_unchanged() {
    let store = MemoryStore::default();
    let controller = unclaimed_controller();
    let before = controller.lock().unwrap().view();
    let view = start_over_core(&controller, &store, |_| async {
        Ok(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: false,
            setup_required: true,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        })
    })
    .await
    .unwrap();
    assert_eq!(view.stage, before.stage);
    assert!(store.get(&owner_checkpoint_key(ORIGIN)).unwrap().is_none());

    let controller = pending_owner_controller(&store);
    let checkpoint = store
        .get(&owner_checkpoint_key(ORIGIN))
        .unwrap()
        .unwrap()
        .to_vec();
    let view = start_over_core(&controller, &store, |_: String| {
        begin_owner_operation(&controller).unwrap();
        std::future::ready(Ok(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: false,
            setup_required: true,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        }))
    })
    .await
    .unwrap();
    assert!(view.owner_resume_pending);
    assert_eq!(
        store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .unwrap()
            .to_vec(),
        checkpoint
    );
}

#[tokio::test]
async fn failed_claim_post_releases_its_in_flight_claim() {
    let controller = unclaimed_controller();
    let store = MemoryStore::default();

    let result = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || Zeroizing::new(RECOVERY_SECRET.into()),
        |_, _| std::future::ready(Err(BridgeError::new("offline", "claim failed"))),
        |_, _, _| std::future::ready(Ok(())),
    )
    .await;

    assert_eq!(result.unwrap_err().code, "offline");
    assert_eq!(controller.lock().unwrap().owner_claim_in_flight, 0);
}

#[tokio::test]
async fn start_over_keeps_refusing_while_any_claim_guard_is_held() {
    let store = MemoryStore::default();
    let controller = pending_owner_controller(&store);
    let epoch = controller.lock().unwrap().operation_epoch;
    let checkpoint = store
        .get(&owner_checkpoint_key(ORIGIN))
        .unwrap()
        .unwrap()
        .to_vec();
    let (first, second) = {
        let mut guard = controller.lock().unwrap();
        guard.owner_claim_in_flight += 2;
        drop(guard);
        (OwnerClaimGuard(&controller), OwnerClaimGuard(&controller))
    };

    drop(first);
    let refused = start_over_core(&controller, &store, |_| async {
        panic!("an in-flight claim must refuse before discovery")
    })
    .await;
    let Err(error) = refused else {
        panic!("a held claim guard must refuse start over");
    };
    assert_eq!(error.code, "operation_conflict");
    assert_eq!(controller.lock().unwrap().owner_claim_in_flight, 1);
    assert_eq!(controller.lock().unwrap().operation_epoch, epoch);
    assert_eq!(
        store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .unwrap()
            .to_vec(),
        checkpoint
    );

    drop(second);
    assert_eq!(controller.lock().unwrap().owner_claim_in_flight, 0);
}

#[tokio::test]
async fn start_over_refuses_a_non_community_instance_without_tombstoning() {
    let store = MemoryStore::default();
    let controller = pending_owner_controller(&store);
    let checkpoint = store
        .get(&owner_checkpoint_key(ORIGIN))
        .unwrap()
        .unwrap()
        .to_vec();

    let view = start_over_core(&controller, &store, |_| async {
        Ok(InstanceInfo {
            mode: DeploymentMode::Hosted,
            claimed: false,
            setup_required: false,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        })
    })
    .await
    .unwrap();

    assert!(view.owner_resume_pending);
    assert_eq!(
        store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .unwrap()
            .to_vec(),
        checkpoint
    );
}

#[tokio::test]
async fn cancellation_during_native_prompt_never_activates_a_different_profile() {
    let controller = Arc::new(unclaimed_controller());
    let store = MemoryStore::default();
    let active_profile = Arc::new(Mutex::new("existing-profile"));
    let prompt_controller = controller.clone();
    let activation = active_profile.clone();

    let completed = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        move |purpose| {
            if purpose == PassphrasePurpose::SetupToken {
                cancel_owner_operation(&prompt_controller).unwrap();
            }
            std::future::ready(prompt(purpose))
        },
        || Zeroizing::new(RECOVERY_SECRET.into()),
        |_, _| std::future::ready(Ok(String::new())),
        move |_, _, _| {
            *activation.lock().unwrap() = "new-owner-profile";
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();

    assert_eq!(completed, OwnerCreation::Cancelled);
    assert_eq!(*active_profile.lock().unwrap(), "existing-profile");
    assert!(store.get(&owner_checkpoint_key(ORIGIN)).unwrap().is_none());
    assert!(!controller.lock().unwrap().ready);
}

#[tokio::test]
async fn activated_owner_creation_reports_supersession_after_tombstoning_the_checkpoint() {
    let controller = Arc::new(unclaimed_controller());
    let store = MemoryStore::default();
    let activation_controller = controller.clone();

    let outcome = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || Zeroizing::new(RECOVERY_SECRET.into()),
        |_, request| std::future::ready(Ok(claim_response(&request, false))),
        move |_, _, _| {
            cancel_owner_operation(&activation_controller).unwrap();
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome, OwnerCreation::Activated { superseded: true });
    assert_eq!(
        store
            .get(&owner_checkpoint_key(ORIGIN))
            .unwrap()
            .map(|value| value.to_vec()),
        Some(Vec::new())
    );
    let controller = controller.lock().unwrap();
    assert!(controller.ready);
    assert!(controller.owner);
    assert_eq!(controller.view().stage, "ready");
    assert_eq!(controller.view().owner, Some(true));
}

#[tokio::test]
async fn superseded_activation_does_not_mark_a_different_origin_ready() {
    let controller = Arc::new(unclaimed_controller());
    let store = MemoryStore::default();
    let activation_controller = controller.clone();

    let outcome = create_owner_core(
        &controller,
        &store,
        None,
        String::new(),
        |purpose| std::future::ready(prompt(purpose)),
        || Zeroizing::new(RECOVERY_SECRET.into()),
        |_, request| std::future::ready(Ok(claim_response(&request, false))),
        move |_, _, _| {
            cancel_owner_operation(&activation_controller).unwrap();
            let mut controller = activation_controller.lock().unwrap();
            controller.origin = Some("https://different-origin.test".into());
            controller.info = Some(InstanceInfo {
                mode: DeploymentMode::Community,
                claimed: false,
                setup_required: true,
                password_auth: true,
                qr_pairing: true,
                shared_secret_pairing: true,
            });
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome, OwnerCreation::Activated { superseded: true });
    let controller = controller.lock().unwrap();
    assert!(!controller.ready);
    assert!(!controller.owner);
    assert_eq!(controller.view().stage, "setup");
}

fn ready_controller() -> Controller {
    Controller {
        origin: Some(ORIGIN.into()),
        info: Some(InstanceInfo {
            mode: DeploymentMode::Community,
            claimed: true,
            setup_required: false,
            password_auth: true,
            qr_pairing: true,
            shared_secret_pairing: true,
        }),
        ..Controller::default()
    }
}

fn invitation_status(state: EnrollmentState, expires_in_seconds: u32) -> InvitationStatus {
    InvitationStatus {
        state,
        expires_in_seconds,
        claim: None,
        transcript: None,
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    }
}

fn waiting_phone_controller(
    invitation_id: uuid::Uuid,
    expires_in_seconds: u32,
) -> Mutex<Controller> {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            RECOVERY_SECRET.into(),
        )
        .unwrap();
    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id,
                expires_in_seconds,
            })
            .unwrap(),
        )
        .unwrap();
    Mutex::new(Controller {
        client: Some(owner),
        invitation_id: Some(invitation_id),
        invitation: Some(invitation_status(
            EnrollmentState::Waiting,
            expires_in_seconds,
        )),
        invitation_method: Some(EnrollmentMethod::Transfer),
        ready: true,
        owner: true,
        ..ready_controller()
    })
}

fn claimed_phone_fixture(method: EnrollmentMethod) -> (Mutex<Controller>, EnrollmentClient) {
    let (controller, recipient, _, _) = claimed_phone_fixture_with_material(method);
    (controller, recipient)
}

fn claimed_phone_fixture_with_material(
    method: EnrollmentMethod,
) -> (
    Mutex<Controller>,
    EnrollmentClient,
    KeyProfile,
    VaultCheckHeader,
) {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    let owner_request: ClaimInstanceRequest = serde_json::from_str(
        &owner
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                RECOVERY_SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    let invitation: CreateInvitationRequest =
        serde_json::from_str(&owner.create_phone_invitation(method).unwrap()).unwrap();
    let invitation_id = uuid::Uuid::from_u128(7);
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id,
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let qr = owner.get_qr_payload().unwrap();
    let mut recipient =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let claim_request: ClaimInvitationRequest =
        serde_json::from_str(&recipient.claim_phone_invitation(qr).unwrap()).unwrap();
    let profile: peppy_crypto::KeyProfile =
        serde_json::from_value(owner_request.material.profile.clone()).unwrap();
    let header = peppy_crypto::create_vault_check_header(
        &peppy_crypto::derive_root_key(RECOVERY_SECRET, &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    recipient
        .consume_claim_response(
            serde_json::to_string(&InvitationClaim {
                invitation_id,
                claim_secret: URL_SAFE_NO_PAD.encode([4; 32]),
                origin: ORIGIN.into(),
                vault_id: profile.vault_id,
                fingerprint: owner_request.material.fingerprint.clone(),
                key_epoch: 1,
                method,
                owner_transfer_public_key: invitation.transfer_public_key.clone(),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let transcript = EnrollmentTranscript {
        origin: ORIGIN.into(),
        vault_id: profile.vault_id,
        fingerprint: owner_request.material.fingerprint,
        key_epoch: 1,
        enrollment_id: invitation_id,
        nonce: claim_request.invitation_token_digest,
        owner_transfer_public_key: invitation.transfer_public_key,
        recipient_transfer_public_key: claim_request.transfer_public_key.clone(),
        signing_public_key: claim_request.device.signing_public_key.clone(),
        device_id: claim_request.device.device_id,
        credential_digest: claim_request.credential_digest.clone(),
        role: EnrollmentRole::Gateway,
    };
    let claimed = InvitationStatus {
        state: EnrollmentState::Claimed,
        expires_in_seconds: 300,
        claim: Some(peppy_hosted_api::enrollment::InvitationPublicClaim {
            device: claim_request.device,
            transfer_public_key: transcript.recipient_transfer_public_key.clone(),
            credential_digest: transcript.credential_digest.clone(),
            claim_authenticator: claim_request.claim_authenticator,
        }),
        transcript: Some(transcript),
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    };
    (
        Mutex::new(Controller {
            client: Some(owner),
            invitation_id: Some(invitation_id),
            invitation: Some(claimed),
            invitation_method: Some(method),
            ..ready_controller()
        }),
        recipient,
        profile,
        header,
    )
}

fn session_for_phone_profile(
    profile: &KeyProfile,
) -> (
    crate::session::Session,
    crate::credentials::Binding,
    MemoryStore,
    tempfile::TempDir,
) {
    let binding = crate::credentials::Binding {
        origin: ORIGIN.into(),
        vault_id: profile.vault_id.to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
    };
    let store = MemoryStore::default();
    let credential =
        crate::credentials::parse_credential(&crate::credentials::tests::credential_json(
            ORIGIN,
            &binding.vault_id,
            &binding.device_id,
            crate::credentials::tests::TOKEN,
        ))
        .unwrap();
    crate::credentials::store_credential(&store, &credential).unwrap();
    let root = tempfile::tempdir().unwrap();
    let session =
        crate::session::open_session(root.path(), &store, &binding, &[], crate::tests::noop())
            .unwrap();
    (session, binding, store, root)
}

#[test]
fn transfer_phone_approval_preparation_never_reads_or_prompts_for_a_secret() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);

    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();

    assert_eq!(preparation.invitation_id, uuid::Uuid::from_u128(7));
    assert_eq!(preparation.method, EnrollmentMethod::Transfer);
}

#[test]
fn handoff_recovery_accepts_only_the_invitation_profile_and_epoch() {
    let profile = KeyProfile::new(uuid::Uuid::new_v4(), 1).unwrap();
    let preparation = PhoneApprovalPreparation {
        invitation_id: uuid::Uuid::new_v4(),
        claim_digest: String::new(),
        method: EnrollmentMethod::Transfer,
        vault_id: profile.vault_id,
        key_epoch: profile.key_epoch,
        fingerprint: profile.fingerprint().unwrap(),
    };

    assert!(phone_profile_matches(&profile, &preparation).unwrap());
    let wrong_epoch = KeyProfile::new(preparation.vault_id, preparation.key_epoch + 1).unwrap();
    assert!(!phone_profile_matches(&wrong_epoch, &preparation).unwrap());
}

#[test]
fn phone_approval_refuses_a_transcript_changed_after_preparation() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .transcript
        .as_mut()
        .unwrap()
        .key_epoch += 1;

    assert!(!invitation_is_current(
        &controller.lock().unwrap(),
        preparation.invitation_id,
        &preparation.claim_digest,
    ));
}

#[test]
fn phone_approval_submit_requires_the_prepared_claim_to_remain_current() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();

    assert!(phone_approval_submit_is_fresh(&controller, &preparation).unwrap());

    controller.lock().unwrap().invitation_method = Some(EnrollmentMethod::SharedSecret);
    assert!(!phone_approval_submit_is_fresh(&controller, &preparation).unwrap());
}

#[test]
fn phone_approval_submit_rejects_a_replaced_invitation_id() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();

    controller.lock().unwrap().invitation_id = Some(uuid::Uuid::new_v4());

    assert!(!phone_approval_submit_is_fresh(&controller, &preparation).unwrap());
}

#[test]
fn phone_approval_submit_rejects_a_changed_claim_digest() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();

    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .transcript
        .as_mut()
        .unwrap()
        .key_epoch += 1;

    let (_, changed_digest) = claimed_phone_invitation(&controller.lock().unwrap()).unwrap();
    assert_ne!(preparation.claim_digest, changed_digest);
    assert!(!phone_approval_submit_is_fresh(&controller, &preparation).unwrap());
}

#[test]
fn phone_approval_rejects_a_forged_claimed_status() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .transcript
        .as_mut()
        .unwrap()
        .enrollment_id = uuid::Uuid::new_v4();

    let Err(error) = prepare_phone_approval_without_secret(&controller) else {
        panic!("forged claimed status must fail");
    };

    assert_eq!(error.code, "enrollment");
}

#[test]
fn shared_secret_phone_approval_needs_no_stored_secret() {
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::SharedSecret);

    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();

    assert_eq!(preparation.method, EnrollmentMethod::SharedSecret);
}

#[test]
fn only_an_unavailable_verified_handoff_capability_can_trigger_recovery() {
    assert!(handoff_capability_unavailable(
        &peppy_hosted_client::HostedClientError::KeysUnavailable
    ));
    assert!(!handoff_capability_unavailable(
        &peppy_hosted_client::HostedClientError::Crypto
    ));
    assert!(!handoff_capability_unavailable(
        &peppy_hosted_client::HostedClientError::InvalidProfile
    ));
}

#[test]
fn verified_unlock_saves_a_missing_binding_secret_without_replacing_an_existing_value() {
    let binding_account = active_binding().vault_secret_account();
    let store = MemoryStore::default();

    save_verified_vault_secret_if_empty(&store, &binding_account, RECOVERY_SECRET).unwrap();
    assert_eq!(
        stored(&store, &binding_account).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );

    save_verified_vault_secret_if_empty(&store, &binding_account, "replacement").unwrap();
    assert_eq!(
        stored(&store, &binding_account).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
}

#[test]
fn recovered_cached_owner_creates_a_phone_handoff_without_changing_the_active_epoch() {
    let (controller, mut recipient, profile, header) =
        claimed_phone_fixture_with_material(EnrollmentMethod::Transfer);
    let (session, binding, store, root) = session_for_phone_profile(&profile);
    session
        .client
        .unlock(&profile, &header, RECOVERY_SECRET)
        .unwrap();
    let cache = session
        .client
        .export_native_key_cache(profile.key_epoch)
        .unwrap();
    store
        .set(
            &binding.key_cache_account(profile.key_epoch),
            cache.native_storage_bytes(),
        )
        .unwrap();
    drop(session);
    let session = crate::session::open_session(
        root.path(),
        &store,
        &binding,
        &[profile.key_epoch],
        crate::tests::noop(),
    )
    .unwrap();
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();
    assert_eq!(
        session.client.key_status().unwrap().active_epoch,
        Some(profile.key_epoch)
    );

    assert!(recover_phone_handoff_after_fetch(
        &session,
        &binding,
        &preparation,
        &profile,
        &header,
        RECOVERY_SECRET,
    )
    .unwrap());
    assert!(futures_util::FutureExt::now_or_never(session.replay_wake.notified()).is_some());
    assert_eq!(
        session.client.key_status().unwrap().active_epoch,
        Some(profile.key_epoch)
    );
    let request = prepare_phone_approval_request(&controller, &preparation, &session)
        .unwrap()
        .unwrap()
        .unwrap();
    let mut approved = controller.lock().unwrap().invitation.clone().unwrap();
    approved.state = EnrollmentState::Approved;
    let request: peppy_hosted_api::enrollment::ApproveInvitationRequest =
        serde_json::from_str(&request).unwrap();
    approved.encrypted_key_package = request.encrypted_key_package;
    approved.transfer_nonce = request.transfer_nonce;
    assert!(!recipient
        .confirm_phone_invitation(serde_json::to_string(&approved).unwrap(), None)
        .unwrap()
        .is_empty());
}

#[test]
fn recovery_with_no_secret_wrong_secret_or_stale_material_creates_no_phone_request() {
    let (controller, _, profile, header) =
        claimed_phone_fixture_with_material(EnrollmentMethod::Transfer);
    let (session, binding, store, root) = session_for_phone_profile(&profile);
    session
        .client
        .unlock(&profile, &header, RECOVERY_SECRET)
        .unwrap();
    let cache = session
        .client
        .export_native_key_cache(profile.key_epoch)
        .unwrap();
    store
        .set(
            &binding.key_cache_account(profile.key_epoch),
            cache.native_storage_bytes(),
        )
        .unwrap();
    drop(session);
    let session = crate::session::open_session(
        root.path(),
        &store,
        &binding,
        &[profile.key_epoch],
        crate::tests::noop(),
    )
    .unwrap();
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();

    assert_eq!(
        stored_vault_secret(&MemoryStore::default(), &binding.vault_secret_account())
            .unwrap_err()
            .code,
        "vault-secret-unavailable"
    );
    assert_eq!(
        recover_phone_handoff_after_fetch(
            &session,
            &binding,
            &preparation,
            &profile,
            &header,
            "wrong secret",
        )
        .unwrap_err()
        .code,
        "vault-secret-mismatch"
    );
    let swapped_binding = crate::credentials::Binding {
        device_id: uuid::Uuid::new_v4().to_string(),
        ..binding.clone()
    };
    assert!(!phone_handoff_recovery_is_current(
        &controller,
        &session,
        &swapped_binding,
        &preparation,
    )
    .unwrap());
    assert!(!recover_phone_handoff_after_fetch(
        &session,
        &swapped_binding,
        &preparation,
        &profile,
        &header,
        RECOVERY_SECRET,
    )
    .unwrap());
    assert!(matches!(
        prepare_phone_approval_request(&controller, &preparation, &session).unwrap(),
        Err(peppy_hosted_client::HostedClientError::KeysUnavailable)
    ));
}

#[test]
fn changed_claim_or_fetched_header_never_creates_a_phone_request() {
    let (controller, _, profile, _header) =
        claimed_phone_fixture_with_material(EnrollmentMethod::Transfer);
    let (session, binding, _, _) = session_for_phone_profile(&profile);
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .transcript
        .as_mut()
        .unwrap()
        .key_epoch += 1;

    assert!(
        !phone_handoff_recovery_is_current(&controller, &session, &binding, &preparation,).unwrap()
    );
    assert!(
        prepare_phone_approval_request(&controller, &preparation, &session)
            .unwrap()
            .unwrap()
            .is_none()
    );

    let (controller, _, profile, _) =
        claimed_phone_fixture_with_material(EnrollmentMethod::Transfer);
    let (session, binding, _, _) = session_for_phone_profile(&profile);
    let preparation = prepare_phone_approval_without_secret(&controller).unwrap();
    let other = KeyProfile::new(profile.vault_id, profile.key_epoch + 1).unwrap();
    let bad_header = peppy_crypto::create_vault_check_header(
        &peppy_crypto::derive_root_key(RECOVERY_SECRET, &other).unwrap(),
        other,
    )
    .unwrap();

    assert_eq!(
        recover_phone_handoff_after_fetch(
            &session,
            &binding,
            &preparation,
            &profile,
            &bad_header,
            RECOVERY_SECRET,
        )
        .unwrap_err()
        .code,
        "enrollment"
    );
    assert!(matches!(
        prepare_phone_approval_request(&controller, &preparation, &session).unwrap(),
        Err(peppy_hosted_client::HostedClientError::KeysUnavailable)
    ));
}

#[test]
fn invitation_views_map_waiting_approved_and_completed_stages() {
    let mut controller = ready_controller();
    controller.invitation = Some(invitation_status(EnrollmentState::Waiting, 300));
    assert_eq!(controller.view().stage, "waiting_phone");

    controller.invitation = Some(invitation_status(EnrollmentState::Approved, 0));
    assert_eq!(controller.view().stage, "phone_approved");

    controller.invitation = Some(invitation_status(EnrollmentState::Confirmed, 0));
    assert_eq!(controller.view().stage, "phone_connected");

    controller.invitation = Some(invitation_status(EnrollmentState::Consumed, 0));
    assert_eq!(controller.view().stage, "phone_connected");

    controller.invitation = Some(invitation_status(EnrollmentState::Expired, 0));
    assert_eq!(controller.view().stage, "expired");
}

#[test]
fn approved_invitation_ignores_later_stale_statuses_until_completion() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    {
        let mut controller = controller.lock().unwrap();
        controller.invitation.as_mut().unwrap().state = EnrollmentState::Approved;
    }

    let expired = invitation_status(EnrollmentState::Expired, 0);
    apply_refreshed_invitation_status(&controller, invitation_id, expired).unwrap();
    assert_eq!(controller.lock().unwrap().view().stage, "phone_approved");

    let consumed = {
        let controller = controller.lock().unwrap();
        let mut status = controller.invitation.clone().unwrap();
        status.state = EnrollmentState::Consumed;
        status
    };
    apply_refreshed_invitation_status(&controller, invitation_id, consumed).unwrap();
    assert_eq!(controller.lock().unwrap().view().stage, "phone_connected");
}

/// A second recipient claims the same displayed QR. Its claim digest must differ from the first.
fn second_claim_status(
    controller: &Mutex<Controller>,
    first: &InvitationStatus,
) -> InvitationStatus {
    let transcript = first.transcript.as_ref().unwrap();
    let (qr, method, invitation_id) = {
        let controller = controller.lock().unwrap();
        (
            controller
                .client
                .as_ref()
                .unwrap()
                .get_qr_payload()
                .unwrap(),
            controller.invitation_method.unwrap(),
            controller.invitation_id.unwrap(),
        )
    };
    let mut recipient =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "second phone".into()).unwrap();
    let claim_request: ClaimInvitationRequest =
        serde_json::from_str(&recipient.claim_phone_invitation(qr).unwrap()).unwrap();
    recipient
        .consume_claim_response(
            serde_json::to_string(&InvitationClaim {
                invitation_id,
                claim_secret: URL_SAFE_NO_PAD.encode([5; 32]),
                origin: ORIGIN.into(),
                vault_id: transcript.vault_id,
                fingerprint: transcript.fingerprint.clone(),
                key_epoch: transcript.key_epoch,
                method,
                owner_transfer_public_key: transcript.owner_transfer_public_key.clone(),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let transcript = EnrollmentTranscript {
        origin: ORIGIN.into(),
        vault_id: transcript.vault_id,
        fingerprint: transcript.fingerprint.clone(),
        key_epoch: transcript.key_epoch,
        enrollment_id: invitation_id,
        nonce: claim_request.invitation_token_digest,
        owner_transfer_public_key: transcript.owner_transfer_public_key.clone(),
        recipient_transfer_public_key: claim_request.transfer_public_key.clone(),
        signing_public_key: claim_request.device.signing_public_key.clone(),
        device_id: claim_request.device.device_id,
        credential_digest: claim_request.credential_digest.clone(),
        role: EnrollmentRole::Gateway,
    };
    InvitationStatus {
        state: EnrollmentState::Claimed,
        expires_in_seconds: 300,
        claim: Some(peppy_hosted_api::enrollment::InvitationPublicClaim {
            device: claim_request.device,
            transfer_public_key: transcript.recipient_transfer_public_key.clone(),
            credential_digest: transcript.credential_digest.clone(),
            claim_authenticator: claim_request.claim_authenticator,
        }),
        transcript: Some(transcript),
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    }
}

/// Shows a waiting QR, then pins the first valid claim A from that same QR.
fn waiting_qr_with_first_claim_pinned() -> (Mutex<Controller>, InvitationStatus) {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, _, _, _) = claimed_phone_fixture_with_material(EnrollmentMethod::Transfer);
    let claim_a = controller.lock().unwrap().invitation.clone().unwrap();
    apply_refreshed_invitation_status(
        &controller,
        invitation_id,
        invitation_status(EnrollmentState::Waiting, 300),
    )
    .unwrap();
    apply_refreshed_invitation_status(&controller, invitation_id, claim_a.clone()).unwrap();
    assert_eq!(
        controller
            .lock()
            .unwrap()
            .invitation
            .as_ref()
            .unwrap()
            .state,
        EnrollmentState::Claimed
    );
    (controller, claim_a)
}

#[test]
fn second_valid_claim_after_the_first_pin_is_rejected_until_restart() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, claim_a) = waiting_qr_with_first_claim_pinned();
    assert!(prepare_phone_approval_without_secret(&controller).is_ok());
    let claim_b = second_claim_status(&controller, &claim_a);

    apply_refreshed_invitation_status(&controller, invitation_id, claim_b).unwrap();

    {
        let controller = controller.lock().unwrap();
        assert_eq!(
            controller.invitation.as_ref().unwrap().state,
            EnrollmentState::Expired
        );
        assert!(controller.claim_changed);
    }
    assert!(prepare_phone_approval_without_secret(&controller).is_err());
    apply_refreshed_invitation_status(
        &controller,
        invitation_id,
        invitation_status(EnrollmentState::Waiting, 300),
    )
    .unwrap();
    assert_eq!(controller.lock().unwrap().view().stage, "expired");
}

#[tokio::test]
async fn cancelling_a_claim_mismatch_clears_its_pin_for_a_new_invitation() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let new_id = uuid::Uuid::from_u128(8);
    let (controller, claim_a) = waiting_qr_with_first_claim_pinned();
    let claim_b = second_claim_status(&controller, &claim_a);
    apply_refreshed_invitation_status(&controller, invitation_id, claim_b).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let cancelled = events.clone();
    let created = events.clone();

    rotate_phone_core(
        &controller,
        EnrollmentMethod::Transfer,
        || std::future::ready(Ok(())),
        || {
            cancelled.lock().unwrap().push("cancel");
            // Mirrors the server-confirmed cancellation that `cancel_phone_invitation` runs.
            std::future::ready(clear_confirmed_phone_cancellation(
                &controller,
                invitation_id,
            ))
        },
        move || {
            created.lock().unwrap().push("create");
            std::future::ready(Ok(ready_controller().view()))
        },
    )
    .await
    .unwrap();

    assert_eq!(*events.lock().unwrap(), vec!["cancel", "create"]);
    {
        let mut controller = controller.lock().unwrap();
        assert!(controller.claim_pin.is_none());
        assert!(!controller.claim_changed);
        let client = controller.client.as_mut().unwrap();
        client
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
        client
            .consume_created_invitation(
                serde_json::to_string(&InvitationCreated {
                    invitation_id: new_id,
                    expires_in_seconds: 300,
                })
                .unwrap(),
            )
            .unwrap();
        controller.invitation_id = Some(new_id);
        controller.invitation_method = Some(EnrollmentMethod::Transfer);
    }
    apply_refreshed_invitation_status(
        &controller,
        new_id,
        invitation_status(EnrollmentState::Waiting, 300),
    )
    .unwrap();
    assert_eq!(controller.lock().unwrap().view().stage, "waiting_phone");
}

#[tokio::test]
async fn approved_invitation_never_rotates_or_accepts_a_stale_claimed_replacement() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, claim_a) = waiting_qr_with_first_claim_pinned();
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .state = EnrollmentState::Approved;
    let claim_b = second_claim_status(&controller, &claim_a);

    apply_refreshed_invitation_status(&controller, invitation_id, claim_b).unwrap();

    {
        let controller = controller.lock().unwrap();
        assert_eq!(
            controller.invitation.as_ref().unwrap().state,
            EnrollmentState::Approved
        );
        assert!(!controller.claim_changed);
    }
    assert!(!phone_invitation_is_cancelable(&controller, invitation_id).unwrap());
    let events = Arc::new(Mutex::new(Vec::new()));
    let cancelled = events.clone();
    let created = events.clone();
    rotate_phone_core(
        &controller,
        EnrollmentMethod::Transfer,
        || std::future::ready(Ok(())),
        move || {
            cancelled.lock().unwrap().push("cancel");
            std::future::ready(Ok(()))
        },
        move || {
            created.lock().unwrap().push("create");
            std::future::ready(Ok(ready_controller().view()))
        },
    )
    .await
    .unwrap();
    assert!(events.lock().unwrap().is_empty());
}

#[test]
fn approved_invitation_becomes_connected_only_from_a_confirmed_status() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, claim_a) = waiting_qr_with_first_claim_pinned();
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .state = EnrollmentState::Approved;

    let mut confirmed = claim_a.clone();
    confirmed.state = EnrollmentState::Confirmed;
    apply_refreshed_invitation_status(&controller, invitation_id, confirmed).unwrap();
    assert_eq!(controller.lock().unwrap().view().stage, "phone_connected");

    let mut stale_approved = claim_a;
    stale_approved.state = EnrollmentState::Approved;
    apply_refreshed_invitation_status(&controller, invitation_id, stale_approved).unwrap();
    assert_eq!(controller.lock().unwrap().view().stage, "phone_connected");
}

#[test]
fn delayed_old_invitation_status_cannot_overwrite_a_newer_invitation() {
    let old_id = uuid::Uuid::from_u128(7);
    let new_id = uuid::Uuid::from_u128(8);
    let controller = waiting_phone_controller(old_id, 300);
    {
        let mut controller = controller.lock().unwrap();
        controller
            .client
            .as_mut()
            .unwrap()
            .clear_cancelled_owner_invitation(old_id)
            .unwrap();
        let client = controller.client.as_mut().unwrap();
        client
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
        client
            .consume_created_invitation(
                serde_json::to_string(&InvitationCreated {
                    invitation_id: new_id,
                    expires_in_seconds: 300,
                })
                .unwrap(),
            )
            .unwrap();
        controller.invitation_id = Some(new_id);
        controller.invitation = Some(invitation_status(EnrollmentState::Waiting, 300));
    }

    apply_refreshed_invitation_status(
        &controller,
        old_id,
        invitation_status(EnrollmentState::Expired, 0),
    )
    .unwrap();

    let controller = controller.lock().unwrap();
    assert_eq!(controller.invitation_id, Some(new_id));
    assert_eq!(controller.view().stage, "waiting_phone");
}

#[test]
fn claimed_community_checkpoint_is_resumable_without_an_identity() {
    assert!(can_restore_owner_checkpoint(
        DeploymentMode::Community,
        false
    ));
    assert!(!can_restore_owner_checkpoint(
        DeploymentMode::Community,
        true
    ));
    assert!(!can_restore_owner_checkpoint(DeploymentMode::Hosted, false));

    let mut controller = ready_controller();
    controller.owner_resume = true;
    assert_eq!(controller.view().stage, "signin");
    assert!(controller.view().owner_resume_pending);
}

#[test]
fn a_hosted_account_session_moves_hosted_sign_in_to_device_admission() {
    let mut controller = ready_controller();
    controller.info.as_mut().unwrap().mode = DeploymentMode::Hosted;
    assert_eq!(controller.view().stage, "signin");

    assert_eq!(record_hosted_sign_in(&mut controller).stage, "locked");
    assert_eq!(controller.view().stage, "locked");
}

#[test]
fn a_hosted_account_session_never_signs_in_a_community_server() {
    let mut controller = ready_controller();
    controller.hosted_account_session = true;
    assert_eq!(controller.view().stage, "signin");
}

#[test]
fn a_pending_vault_request_wins_over_an_old_owner_checkpoint() {
    let store = MemoryStore::default();
    let owner = pending_owner_controller(&store)
        .into_inner()
        .unwrap()
        .client
        .unwrap();
    let mut request =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    request
        .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
        .unwrap();

    let (client, resumed) = choose_pending_client(Some(owner), Some(request));
    assert!(!resumed);
    assert!(client.unwrap().pending_vault_request().is_some());

    let owner = pending_owner_controller(&store)
        .into_inner()
        .unwrap()
        .client
        .unwrap();
    let (client, resumed) = choose_pending_client(Some(owner), None);
    assert!(resumed);
    assert!(client.unwrap().is_pending_owner_creation_for_origin(ORIGIN));
}

#[test]
fn joining_keeps_a_pending_vault_request_client() {
    let mut request =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    request
        .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
        .unwrap();
    let mut controller = Controller {
        client: Some(request),
        ..ready_controller()
    };
    assert!(admission_client(&mut controller)
        .unwrap()
        .pending_vault_request()
        .is_some());
}

#[test]
fn resuming_on_a_claimed_server_skips_only_the_replayed_setup_code() {
    let controller = Mutex::new(ready_controller());
    assert!(setup_code_required(&controller).unwrap());
    controller.lock().unwrap().owner_resume = true;
    assert!(!setup_code_required(&controller).unwrap());
}

#[test]
fn joining_replaces_only_a_pending_owner_client_and_keeps_its_checkpoint() {
    let store = MemoryStore::default();
    let controller = pending_owner_controller(&store);
    let mut guard = controller.lock().unwrap();
    let client = admission_client(&mut guard).unwrap();
    assert!(!client.is_pending_owner_creation_for_origin(ORIGIN));
    assert!(!guard.owner_resume);
    assert!(store
        .get(&owner_checkpoint_key(ORIGIN))
        .unwrap()
        .is_some_and(|checkpoint| !checkpoint.is_empty()));

    let mut fresh = unclaimed_controller().into_inner().unwrap();
    let before = fresh.client.as_ref().unwrap().checkpoint().unwrap();
    let kept = admission_client(&mut fresh).unwrap().checkpoint().unwrap();
    assert_eq!(before, kept);
}

#[test]
fn manual_admission_flags_follow_the_verified_role() {
    let mut owner = ready_controller();
    set_identity_ready(&mut owner, Some(EnrollmentRole::Owner));
    let owner_view = owner.view();
    assert_eq!(owner_view.stage, "ready");
    assert_eq!(owner_view.owner, Some(true));

    let mut device = ready_controller();
    set_identity_ready(&mut device, Some(EnrollmentRole::Device));
    let device_view = device.view();
    assert_eq!(device_view.stage, "ready");
    assert_eq!(device_view.owner, Some(false));
    assert!(device_view.qr_payload.is_none());

    let mut gateway = ready_controller();
    set_identity_ready(&mut gateway, Some(EnrollmentRole::Gateway));
    assert_eq!(gateway.view().owner, Some(false));
    assert!(gateway.view().has_gateway.is_none());
}

#[test]
fn status_reconciliation_repairs_only_an_unready_owner_controller() {
    let mut owner = ready_controller();
    reconcile_status_core(&mut owner, Some(EnrollmentRole::Owner));
    assert_eq!(owner.view().stage, "ready");
    assert_eq!(owner.view().owner, Some(true));

    let mut device = ready_controller();
    reconcile_status_core(&mut device, Some(EnrollmentRole::Device));
    assert_eq!(device.view().stage, "signin");
    assert_eq!(device.view().owner, None);
}

#[tokio::test]
async fn phone_rotation_only_replaces_expiring_or_expired_invitations() {
    for (status, expected_events) in [
        (invitation_status(EnrollmentState::Claimed, 10), vec![]),
        (invitation_status(EnrollmentState::Approved, 0), vec![]),
        (invitation_status(EnrollmentState::Waiting, 290), vec![]),
        (
            invitation_status(EnrollmentState::Expired, 0),
            vec!["cancel", "create"],
        ),
        (
            invitation_status(EnrollmentState::Waiting, 15),
            vec!["cancel", "create"],
        ),
    ] {
        let controller = Mutex::new(Controller {
            invitation_id: Some(uuid::Uuid::nil()),
            invitation: Some(status),
            invitation_method: Some(EnrollmentMethod::Transfer),
            ..ready_controller()
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let cancelled = events.clone();
        let created = events.clone();

        rotate_phone_core(
            &controller,
            EnrollmentMethod::Transfer,
            || std::future::ready(Ok(())),
            move || {
                cancelled.lock().unwrap().push("cancel");
                std::future::ready(Ok(()))
            },
            move || {
                created.lock().unwrap().push("create");
                std::future::ready(Ok(ready_controller().view()))
            },
        )
        .await
        .unwrap();

        assert_eq!(*events.lock().unwrap(), expected_events);
    }
}

#[tokio::test]
async fn invitation_limit_cancels_the_old_invitation_then_returns_expired() {
    let controller = Mutex::new(Controller {
        invitation_id: Some(uuid::Uuid::nil()),
        invitation: Some(invitation_status(EnrollmentState::Expired, 0)),
        ..ready_controller()
    });
    let cancellations = Arc::new(AtomicUsize::new(0));
    let cancelled = cancellations.clone();

    let view = rotate_phone_core(
        &controller,
        EnrollmentMethod::Transfer,
        || std::future::ready(Ok(())),
        move || {
            cancelled.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(()))
        },
        || std::future::ready(Err(BridgeError::new("active_invitation_limit", "limit"))),
    )
    .await
    .unwrap();

    assert_eq!(cancellations.load(Ordering::SeqCst), 1);
    assert_eq!(view.stage, "expired");
}

#[tokio::test]
async fn phone_rotation_replaces_a_waiting_invitation_for_a_new_method() {
    let controller = Mutex::new(Controller {
        invitation_id: Some(uuid::Uuid::nil()),
        invitation: Some(invitation_status(EnrollmentState::Waiting, 290)),
        invitation_method: Some(EnrollmentMethod::Transfer),
        ..ready_controller()
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let cancelled = events.clone();
    let created = events.clone();

    rotate_phone_core(
        &controller,
        EnrollmentMethod::SharedSecret,
        || std::future::ready(Ok(())),
        move || {
            cancelled.lock().unwrap().push("cancel");
            std::future::ready(Ok(()))
        },
        move || {
            created.lock().unwrap().push("create");
            std::future::ready(Ok(ready_controller().view()))
        },
    )
    .await
    .unwrap();

    assert_eq!(*events.lock().unwrap(), ["cancel", "create"]);
}

#[tokio::test]
async fn phone_rotation_creates_directly_without_an_active_invitation() {
    let controller = Mutex::new(ready_controller());
    let events = Arc::new(Mutex::new(Vec::new()));
    let refreshed = events.clone();
    let cancelled = events.clone();
    let created = events.clone();

    rotate_phone_core(
        &controller,
        EnrollmentMethod::Transfer,
        move || {
            refreshed.lock().unwrap().push("refresh");
            std::future::ready(Ok(()))
        },
        move || {
            cancelled.lock().unwrap().push("cancel");
            std::future::ready(Ok(()))
        },
        move || {
            created.lock().unwrap().push("create");
            std::future::ready(Ok(ready_controller().view()))
        },
    )
    .await
    .unwrap();

    assert_eq!(*events.lock().unwrap(), ["create"]);
}

#[tokio::test]
async fn cancel_phone_leaves_a_claimed_invitation_untouched() {
    let controller = Mutex::new(Controller {
        invitation_id: Some(uuid::Uuid::nil()),
        invitation: Some(invitation_status(EnrollmentState::Claimed, 10)),
        ..ready_controller()
    });
    let cancellations = Arc::new(AtomicUsize::new(0));
    let cancelled = cancellations.clone();

    let view = cancel_phone_core(
        &controller,
        || std::future::ready(Ok(())),
        move || {
            cancelled.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();

    assert_eq!(view.stage, "verify_phone");
    assert_eq!(cancellations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn confirmed_cancellation_clears_the_real_owner_client_for_a_new_qr() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);

    cancel_phone_core(
        &controller,
        || std::future::ready(Ok(())),
        || {
            std::future::ready(clear_confirmed_phone_cancellation(
                &controller,
                invitation_id,
            ))
        },
    )
    .await
    .unwrap();

    let mut controller = controller.lock().unwrap();
    assert!(controller.invitation_id.is_none());
    let client = controller.client.as_mut().unwrap();
    client
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    client
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: uuid::Uuid::from_u128(8),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    assert!(client.get_qr_payload().is_ok());
}

#[tokio::test]
async fn repeated_confirmed_cancellation_is_harmless() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);

    for _ in 0..2 {
        cancel_phone_core(
            &controller,
            || std::future::ready(Ok(())),
            || {
                std::future::ready(clear_confirmed_phone_cancellation(
                    &controller,
                    invitation_id,
                ))
            },
        )
        .await
        .unwrap();
    }

    assert!(controller.lock().unwrap().invitation_id.is_none());
}

#[tokio::test]
async fn failed_phone_cancellation_preserves_the_real_owner_qr() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);
    let qr = controller
        .lock()
        .unwrap()
        .client
        .as_ref()
        .unwrap()
        .get_qr_payload()
        .unwrap();

    assert!(cancel_phone_core(
        &controller,
        || std::future::ready(Ok(())),
        || std::future::ready(Err(BridgeError::new("offline", "offline"))),
    )
    .await
    .is_err());

    let controller = controller.lock().unwrap();
    assert_eq!(controller.invitation_id, Some(invitation_id));
    assert_eq!(
        controller
            .client
            .as_ref()
            .unwrap()
            .get_qr_payload()
            .unwrap(),
        qr
    );
}

#[test]
fn stale_confirmed_cancellation_preserves_a_newer_invitation() {
    let old_id = uuid::Uuid::from_u128(7);
    let new_id = uuid::Uuid::from_u128(8);
    let controller = waiting_phone_controller(old_id, 300);
    {
        let mut controller = controller.lock().unwrap();
        controller
            .client
            .as_mut()
            .unwrap()
            .clear_cancelled_owner_invitation(old_id)
            .unwrap();
        let client = controller.client.as_mut().unwrap();
        client
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
        client
            .consume_created_invitation(
                serde_json::to_string(&InvitationCreated {
                    invitation_id: new_id,
                    expires_in_seconds: 300,
                })
                .unwrap(),
            )
            .unwrap();
        controller.invitation_id = Some(new_id);
    }

    clear_confirmed_phone_cancellation(&controller, old_id).unwrap();

    let controller = controller.lock().unwrap();
    assert_eq!(controller.invitation_id, Some(new_id));
    assert!(controller.client.as_ref().unwrap().get_qr_payload().is_ok());
}

#[test]
fn delayed_generic_cancellation_preserves_a_newer_phone_flow() {
    let old_id = uuid::Uuid::from_u128(7);
    let new_id = uuid::Uuid::from_u128(8);
    let controller = waiting_phone_controller(old_id, 300);
    {
        let mut controller = controller.lock().unwrap();
        controller.operation_epoch = 9;
        controller
            .client
            .as_mut()
            .unwrap()
            .clear_cancelled_owner_invitation(old_id)
            .unwrap();
        let client = controller.client.as_mut().unwrap();
        client
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
        client
            .consume_created_invitation(
                serde_json::to_string(&InvitationCreated {
                    invitation_id: new_id,
                    expires_in_seconds: 300,
                })
                .unwrap(),
            )
            .unwrap();
        controller.invitation_id = Some(new_id);
        controller.invitation = Some(invitation_status(EnrollmentState::Waiting, 300));
    }

    finish_enrollment_cancel(&controller, &MemoryStore::default(), 8, Some(old_id)).unwrap();

    let controller = controller.lock().unwrap();
    assert_eq!(controller.invitation_id, Some(new_id));
    assert!(controller.client.as_ref().unwrap().get_qr_payload().is_ok());
}

#[test]
fn stale_owner_draft_is_dropped_before_a_rebuilt_client_creates_again() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);
    {
        let mut controller = controller.lock().unwrap();
        controller
            .client
            .as_mut()
            .unwrap()
            .clear_cancelled_owner_invitation(invitation_id)
            .unwrap();
        controller.invitation_id = None;
        controller.invitation = None;
        controller.invitation_method = None;
        controller.operation_epoch = 8;
        controller.phone_operation_epoch = Some(7);
        controller
            .client
            .as_mut()
            .unwrap()
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
    }

    discard_owner_draft(&controller, 7).unwrap();
    assert!(controller.lock().unwrap().client.is_none());

    let mut replacement =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    replacement
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            RECOVERY_SECRET.into(),
        )
        .unwrap();
    assert!(replacement
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .is_ok());
}

#[test]
fn terminal_or_expired_invitation_is_retired_before_creating_another_phone() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let next_id = uuid::Uuid::from_u128(8);
    let controller = waiting_phone_controller(invitation_id, 300);
    {
        let mut controller = controller.lock().unwrap();
        controller.invitation.as_mut().unwrap().state = EnrollmentState::Consumed;
        retire_terminal_phone_invitation(&mut controller).unwrap();
        assert!(controller.invitation_id.is_none());
        let client = controller.client.as_mut().unwrap();
        client
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
        client
            .consume_created_invitation(
                serde_json::to_string(&InvitationCreated {
                    invitation_id: next_id,
                    expires_in_seconds: 300,
                })
                .unwrap(),
            )
            .unwrap();
        controller.invitation_id = Some(next_id);
        controller.invitation = Some(invitation_status(EnrollmentState::Waiting, 300));
    }

    let controller = controller.lock().unwrap();
    assert_eq!(controller.invitation_id, Some(next_id));
    assert!(controller.client.as_ref().unwrap().get_qr_payload().is_ok());

    let expired = waiting_phone_controller(uuid::Uuid::from_u128(9), 300);
    {
        let mut expired = expired.lock().unwrap();
        expired.invitation.as_mut().unwrap().state = EnrollmentState::Expired;
        retire_terminal_phone_invitation(&mut expired).unwrap();
        assert!(expired
            .client
            .as_mut()
            .unwrap()
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .is_ok());
    }
}

#[test]
fn reopened_status_retires_consumed_connection_before_the_next_phone_create() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .state = EnrollmentState::Consumed;

    assert_eq!(enrollment_status_entry(&controller).unwrap(), (false, None));
    let mut controller = controller.lock().unwrap();
    assert_eq!(controller.view().stage, "ready");
    controller
        .client
        .as_mut()
        .unwrap()
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
}

#[tokio::test]
async fn rotate_retires_a_stored_completion_without_cancelling_it() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .state = EnrollmentState::Consumed;
    let events = Arc::new(Mutex::new(Vec::new()));
    let refreshed = events.clone();
    let cancelled = events.clone();
    let created = events.clone();

    rotate_phone_core(
        &controller,
        EnrollmentMethod::Transfer,
        move || {
            refreshed.lock().unwrap().push("refresh");
            std::future::ready(Ok(()))
        },
        move || {
            cancelled.lock().unwrap().push("cancel");
            std::future::ready(Ok(()))
        },
        move || {
            created.lock().unwrap().push("create");
            std::future::ready(Ok(ready_controller().view()))
        },
    )
    .await
    .unwrap();

    assert_eq!(*events.lock().unwrap(), ["create"]);
}

#[test]
fn failed_second_add_keeps_the_first_draft_marker_for_stale_cleanup() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let controller = waiting_phone_controller(invitation_id, 300);
    {
        let mut controller = controller.lock().unwrap();
        controller
            .client
            .as_mut()
            .unwrap()
            .clear_cancelled_owner_invitation(invitation_id)
            .unwrap();
        controller.invitation_id = None;
        controller.invitation = None;
        controller.phone_operation_epoch = Some(7);
        controller
            .client
            .as_mut()
            .unwrap()
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap();
        assert!(controller
            .client
            .as_mut()
            .unwrap()
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .is_err());
        assert_eq!(controller.phone_operation_epoch, Some(7));
    }

    discard_owner_draft(&controller, 7).unwrap();
    assert!(controller.lock().unwrap().client.is_none());
}

#[test]
fn generic_cancellation_without_a_phone_retains_its_original_cleanup() {
    let store = MemoryStore::default();
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    client
        .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
        .unwrap();
    let controller = Mutex::new(Controller {
        client: Some(client),
        owner_resume: true,
        vault_request_state: Some("pending".into()),
        operation_epoch: 8,
        ..ready_controller()
    });

    finish_enrollment_cancel(&controller, &store, 8, None).unwrap();

    let controller = controller.lock().unwrap();
    assert_eq!(controller.operation_epoch, 9);
    assert!(controller.client.is_none());
    assert!(!controller.owner_resume);
    assert!(controller.vault_request_state.is_none());
    assert_eq!(
        stored(&store, &vault_request_checkpoint_key(ORIGIN)).as_deref(),
        Some(b"".as_slice())
    );
}

#[test]
fn generic_cancellation_allows_claimed_but_refuses_approved_phone_invitations() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);

    assert!(phone_invitation_is_cancelable(&controller, invitation_id).unwrap());
    controller
        .lock()
        .unwrap()
        .invitation
        .as_mut()
        .unwrap()
        .state = EnrollmentState::Approved;
    assert!(!phone_invitation_is_cancelable(&controller, invitation_id).unwrap());
}

#[test]
fn completed_explicit_cancellation_of_a_claimed_phone_clears_its_flow() {
    let invitation_id = uuid::Uuid::from_u128(7);
    let (controller, _) = claimed_phone_fixture(EnrollmentMethod::Transfer);
    controller.lock().unwrap().operation_epoch = 8;

    assert!(phone_invitation_is_cancelable(&controller, invitation_id).unwrap());
    finish_enrollment_cancel(&controller, &MemoryStore::default(), 8, Some(invitation_id)).unwrap();

    let controller = controller.lock().unwrap();
    assert!(controller.client.is_none());
    assert!(controller.invitation_id.is_none());
}

#[tokio::test]
async fn no_id_cancellation_preserves_an_owner_draft() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            RECOVERY_SECRET.into(),
        )
        .unwrap();
    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    let controller = Mutex::new(Controller {
        client: Some(owner),
        ready: true,
        owner: true,
        ..ready_controller()
    });

    cancel_phone_core(
        &controller,
        || std::future::ready(Ok(())),
        || std::future::ready(Ok(())),
    )
    .await
    .unwrap();

    let mut client = controller.lock().unwrap().client.take().unwrap();
    assert!(client.owner_invitation_id().is_none());
    client
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: uuid::Uuid::from_u128(7),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    assert!(client.get_qr_payload().is_ok());
}

#[tokio::test]
async fn near_expiry_rotation_replaces_the_real_owner_invitation() {
    let old_id = uuid::Uuid::from_u128(7);
    let new_id = uuid::Uuid::from_u128(8);
    let controller = waiting_phone_controller(old_id, 15);

    rotate_phone_core(
        &controller,
        EnrollmentMethod::Transfer,
        || std::future::ready(Ok(())),
        || std::future::ready(clear_confirmed_phone_cancellation(&controller, old_id)),
        || {
            let mut controller = controller.lock().unwrap();
            let client = controller.client.as_mut().unwrap();
            client
                .create_phone_invitation(EnrollmentMethod::Transfer)
                .unwrap();
            client
                .consume_created_invitation(
                    serde_json::to_string(&InvitationCreated {
                        invitation_id: new_id,
                        expires_in_seconds: 300,
                    })
                    .unwrap(),
                )
                .unwrap();
            controller.invitation_id = Some(new_id);
            controller.invitation = Some(invitation_status(EnrollmentState::Waiting, 300));
            std::future::ready(Ok(controller.view()))
        },
    )
    .await
    .unwrap();

    let controller = controller.lock().unwrap();
    assert_eq!(controller.invitation_id, Some(new_id));
    assert!(controller.client.as_ref().unwrap().get_qr_payload().is_ok());
}

struct BindingWriteFails {
    inner: MemoryStore,
    binding_account: String,
}

impl SecretStore for BindingWriteFails {
    fn get(&self, account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.inner.get(account)
    }

    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
        if account == self.binding_account {
            return Err(BridgeError::new("secure-store-unavailable", "unavailable"));
        }
        self.inner.set(account, secret)
    }
}

fn stored(store: &dyn SecretStore, account: &str) -> Option<Vec<u8>> {
    store.get(account).unwrap().map(|value| value.to_vec())
}

#[tokio::test]
async fn owner_creation_leaves_the_pending_secret_for_the_binding_write() {
    let controller = unclaimed_controller();
    let store = MemoryStore::default();

    assert_eq!(
        create_owner_core(
            &controller,
            &store,
            None,
            String::new(),
            |purpose| std::future::ready(prompt(purpose)),
            || Zeroizing::new(RECOVERY_SECRET.into()),
            |_, request| std::future::ready(Ok(claim_response(&request, false))),
            |_, _, _| std::future::ready(Ok(())),
        )
        .await
        .unwrap(),
        OwnerCreation::Activated { superseded: false }
    );

    assert_eq!(
        stored(&store, &owner_secret_key(ORIGIN)).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
    assert_eq!(
        stored(&store, &owner_checkpoint_key(ORIGIN)).as_deref(),
        Some(&b""[..])
    );
}

#[test]
fn binding_secret_write_clears_pending_secrets_only_after_it_succeeds() {
    let binding_account = active_binding().vault_secret_account();
    let stored_ok = MemoryStore::default();
    stored_ok
        .set(&owner_secret_key(ORIGIN), RECOVERY_SECRET.as_bytes())
        .unwrap();
    persist_binding_secret(&stored_ok, &binding_account, RECOVERY_SECRET, ORIGIN);
    assert_eq!(
        stored(&stored_ok, &binding_account).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
    assert_eq!(
        stored(&stored_ok, &owner_secret_key(ORIGIN)).as_deref(),
        Some(&b""[..])
    );

    let failing = BindingWriteFails {
        inner: MemoryStore::default(),
        binding_account: binding_account.clone(),
    };
    failing
        .set(&owner_secret_key(ORIGIN), RECOVERY_SECRET.as_bytes())
        .unwrap();
    persist_binding_secret(&failing, &binding_account, RECOVERY_SECRET, ORIGIN);
    assert_eq!(
        stored(&failing, &owner_secret_key(ORIGIN)).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
}

#[test]
fn discovery_sweep_moves_a_pending_secret_only_into_an_empty_binding() {
    let binding_account = active_binding().vault_secret_account();
    let store = MemoryStore::default();
    store
        .set(&vault_secret_key(ORIGIN), RECOVERY_SECRET.as_bytes())
        .unwrap();
    sweep_pending_secret(&store, ORIGIN, &binding_account, |_| true).unwrap();
    assert_eq!(
        stored(&store, &binding_account).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
    assert_eq!(
        stored(&store, &vault_secret_key(ORIGIN)).as_deref(),
        Some(&b""[..])
    );

    store
        .set(&owner_secret_key(ORIGIN), b"newer pending value")
        .unwrap();
    sweep_pending_secret(&store, ORIGIN, &binding_account, |_| true).unwrap();
    assert_eq!(
        stored(&store, &binding_account).as_deref(),
        Some(RECOVERY_SECRET.as_bytes())
    );
}

#[test]
fn discovery_sweep_keeps_wrong_and_unrelated_pending_secrets() {
    let binding_account = active_binding().vault_secret_account();
    let store = MemoryStore::default();
    store
        .set(&owner_secret_key(ORIGIN), b"wrong secret")
        .unwrap();
    store
        .set(&vault_secret_key(ORIGIN), b"unrelated secret")
        .unwrap();

    sweep_pending_secret(&store, ORIGIN, &binding_account, |_| false).unwrap();

    assert!(stored(&store, &binding_account).is_none());
    assert_eq!(
        stored(&store, &owner_secret_key(ORIGIN)).as_deref(),
        Some(&b"wrong secret"[..])
    );
    assert_eq!(
        stored(&store, &vault_secret_key(ORIGIN)).as_deref(),
        Some(&b"unrelated secret"[..])
    );
}

#[test]
fn discovery_sweep_clears_duplicate_pending_secret() {
    let binding_account = active_binding().vault_secret_account();
    let store = MemoryStore::default();
    store
        .set(&binding_account, RECOVERY_SECRET.as_bytes())
        .unwrap();
    store
        .set(&owner_secret_key(ORIGIN), RECOVERY_SECRET.as_bytes())
        .unwrap();
    store
        .set(&vault_secret_key(ORIGIN), b"unrelated secret")
        .unwrap();

    sweep_pending_secret(&store, ORIGIN, &binding_account, |_| true).unwrap();

    assert_eq!(
        stored(&store, &owner_secret_key(ORIGIN)).as_deref(),
        Some(&b""[..])
    );
    assert_eq!(
        stored(&store, &vault_secret_key(ORIGIN)).as_deref(),
        Some(&b"unrelated secret"[..])
    );
}

#[test]
fn stored_vault_secret_is_unavailable_when_absent_or_tombstoned() {
    let binding_account = active_binding().vault_secret_account();
    let store = MemoryStore::default();
    assert_eq!(
        stored_vault_secret(&store, &binding_account)
            .unwrap_err()
            .code,
        "vault-secret-unavailable"
    );
    store.set(&binding_account, b"").unwrap();
    assert_eq!(
        stored_vault_secret(&store, &binding_account)
            .unwrap_err()
            .code,
        "vault-secret-unavailable"
    );
    store
        .set(&binding_account, RECOVERY_SECRET.as_bytes())
        .unwrap();
    assert_eq!(
        stored_vault_secret(&store, &binding_account)
            .unwrap()
            .as_str(),
        RECOVERY_SECRET
    );
}

#[test]
fn clearing_a_vault_request_tombstones_its_pending_secret() {
    let store = MemoryStore::default();
    store
        .set(&vault_secret_key(ORIGIN), RECOVERY_SECRET.as_bytes())
        .unwrap();
    let mut controller = ready_controller();
    clear_vault_request_locked(&mut controller, &store, ORIGIN).unwrap();
    assert_eq!(
        stored(&store, &vault_secret_key(ORIGIN)).as_deref(),
        Some(&b""[..])
    );
}

#[test]
fn setup_policy_is_emitted_only_for_an_unclaimed_community_setup() {
    let mut controller = unclaimed_controller().into_inner().unwrap();
    assert_eq!(controller.view().setup_code_required, Some(true));

    controller.info.as_mut().unwrap().setup_required = false;
    assert_eq!(controller.view().setup_code_required, Some(false));

    let ready = ready_controller();
    assert_eq!(ready.view().setup_code_required, None);
    assert_eq!(Controller::default().view().setup_code_required, None);
}

#[test]
fn claim_error_codes_are_whitelisted_from_bounded_json() {
    assert_eq!(
        known_claim_error_code(br#"{"code":"invalid_setup_token"}"#),
        Some("invalid_setup_token")
    );
    assert_eq!(
        known_claim_error_code(br#"{"code":"instance_already_claimed"}"#),
        Some("instance_already_claimed")
    );
    assert_eq!(
        known_claim_error_code(br#"{"code":"setup_window_closed"}"#),
        Some("setup_window_closed")
    );
    assert_eq!(known_claim_error_code(b"invalid_setup_token"), None);
    assert_eq!(
        known_claim_error_code(br#"{"code":"unexpected_server_detail"}"#),
        None
    );
    assert_eq!(
        known_claim_error_code(br#"{"code":"vault_owner_required"}"#),
        Some("vault_owner_required")
    );
}

#[test]
fn setup_window_closed_keeps_the_setup_retry_error_view() {
    assert!(first_claim_error_keeps_setup_view("setup_window_closed"));
    assert!(!first_claim_error_keeps_setup_view("server-rejected"));
}

/// Fails only the first write to `account`, then behaves like `RecordingStore`.
struct FailFirstWrite {
    account: String,
    inner: RecordingStore,
    failed: AtomicBool,
}

impl FailFirstWrite {
    fn to(account: String) -> Self {
        Self {
            account,
            inner: RecordingStore::default(),
            failed: AtomicBool::new(false),
        }
    }
}

impl SecretStore for FailFirstWrite {
    fn get(&self, account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.inner.get(account)
    }

    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
        if account == self.account && !self.failed.swap(true, Ordering::SeqCst) {
            return Err(BridgeError::new("secure-store-unavailable", "unavailable"));
        }
        self.inner.set(account, secret)
    }
}

/// An unclaimed controller whose vault request the server accepted.
fn accepted_vault_request_controller() -> Mutex<Controller> {
    let controller = unclaimed_controller();
    {
        let mut guard = controller.lock().unwrap();
        let client = guard.client.as_mut().unwrap();
        client
            .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
            .unwrap();
        let (_, request_id, _) = client.pending_vault_request().unwrap();
        client
            .accept_vault_request_created(format!(
                "{{\"request_id\":\"{request_id}\",\"expires_in_seconds\":60}}"
            ))
            .unwrap();
        guard.vault_request_state = Some("approved".into());
    }
    controller
}

fn admin_password() -> Zeroizing<String> {
    Zeroizing::new("password long enough".into())
}

fn no_recovery_prompt() -> std::future::Ready<BridgeResult<Option<Zeroizing<String>>>> {
    panic!("a vault phrase must never be requested for this attempt")
}

#[tokio::test]
async fn failed_vault_secret_write_retries_the_verified_phrase_before_checkpoint() {
    let controller = accepted_vault_request_controller();
    let store = FailFirstWrite::to(vault_secret_key(ORIGIN));

    let epoch = begin_owner_operation(&controller).unwrap();
    let error = prepare_vault_creation(
        &controller,
        &store,
        epoch,
        "taylor".into(),
        &admin_password(),
        no_recovery_prompt,
        || Zeroizing::new(RECOVERY_SECRET.into()),
    )
    .await
    .err()
    .unwrap();

    assert_eq!(error.code, "secure-store-unavailable");
    assert!(store.inner.writes.lock().unwrap().is_empty());
    {
        let guard = controller.lock().unwrap();
        assert!(!guard.vault_creation_in_flight);
        assert_eq!(
            guard.owner_passphrase.as_deref().map(String::as_str),
            Some(RECOVERY_SECRET)
        );
    }

    let epoch = begin_owner_operation(&controller).unwrap();
    let prepared = prepare_vault_creation(
        &controller,
        &store,
        epoch,
        "taylor".into(),
        &admin_password(),
        no_recovery_prompt,
        || panic!("the retry must reuse the phrase whose first write failed"),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(prepared.origin, ORIGIN);
    assert_eq!(prepared.passphrase.as_str(), RECOVERY_SECRET);
    assert_eq!(
        store
            .get(&vault_secret_key(ORIGIN))
            .unwrap()
            .map(|value| value.to_vec()),
        Some(RECOVERY_SECRET.as_bytes().to_vec())
    );
    assert_eq!(
        *store.inner.writes.lock().unwrap(),
        vec![
            vault_secret_key(ORIGIN),
            vault_request_checkpoint_key(ORIGIN)
        ]
    );
    assert!(controller.lock().unwrap().vault_creation_in_flight);
}

#[tokio::test]
async fn wrong_recovered_vault_phrase_is_never_retained_or_persisted() {
    let controller = accepted_vault_request_controller();
    controller
        .lock()
        .unwrap()
        .client
        .as_mut()
        .unwrap()
        .create_vault_request(
            "taylor".into(),
            "password long enough".into(),
            RECOVERY_SECRET.into(),
        )
        .unwrap();
    let store = RecordingStore::default();

    let epoch = begin_owner_operation(&controller).unwrap();
    let error = prepare_vault_creation(
        &controller,
        &store,
        epoch,
        "taylor".into(),
        &admin_password(),
        || {
            std::future::ready(Ok(Some(Zeroizing::new(
                "wrong secret with enough separate words".into(),
            ))))
        },
        || panic!("prepared material must be recovered, never regenerated"),
    )
    .await
    .err()
    .unwrap();

    assert_eq!(error.code, "wrong-passphrase");
    assert!(store.writes.lock().unwrap().is_empty());
    assert!(controller.lock().unwrap().owner_passphrase.is_none());

    let epoch = begin_owner_operation(&controller).unwrap();
    let prepared = prepare_vault_creation(
        &controller,
        &store,
        epoch,
        "taylor".into(),
        &admin_password(),
        || std::future::ready(Ok(Some(Zeroizing::new(RECOVERY_SECRET.into())))),
        || panic!("prepared material must be recovered, never regenerated"),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(prepared.passphrase.as_str(), RECOVERY_SECRET);
    assert_eq!(
        *store.writes.lock().unwrap(),
        vec![
            vault_secret_key(ORIGIN),
            vault_request_checkpoint_key(ORIGIN)
        ]
    );
}

#[tokio::test]
async fn failed_vault_checkpoint_write_releases_the_creation_guard() {
    let controller = accepted_vault_request_controller();
    let store = FailFirstWrite::to(vault_request_checkpoint_key(ORIGIN));

    let epoch = begin_owner_operation(&controller).unwrap();
    let error = prepare_vault_creation(
        &controller,
        &store,
        epoch,
        "taylor".into(),
        &admin_password(),
        no_recovery_prompt,
        || Zeroizing::new(RECOVERY_SECRET.into()),
    )
    .await
    .err()
    .unwrap();

    assert_eq!(error.code, "secure-store-unavailable");
    assert_eq!(
        *store.inner.writes.lock().unwrap(),
        vec![vault_secret_key(ORIGIN)]
    );
    assert!(!controller.lock().unwrap().vault_creation_in_flight);

    let epoch = begin_owner_operation(&controller).unwrap();
    let prepared = prepare_vault_creation(
        &controller,
        &store,
        epoch,
        "taylor".into(),
        &admin_password(),
        no_recovery_prompt,
        || panic!("the stored phrase must be reused"),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(prepared.passphrase.as_str(), RECOVERY_SECRET);
    assert!(controller.lock().unwrap().vault_creation_in_flight);
}

async fn unaccepted_resubmit_fixture() -> (Mutex<Controller>, MemoryStore, String, Vec<u8>) {
    let controller = unclaimed_controller();
    let (request, checkpoint) = {
        let mut guard = controller.lock().unwrap();
        guard.vault_request_state = Some("pending".into());
        let client = guard.client.as_mut().unwrap();
        let request = client
            .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
            .unwrap();
        (request, client.checkpoint().unwrap())
    };
    (controller, MemoryStore::default(), request, checkpoint)
}

#[tokio::test]
async fn definitive_resubmit_rejection_finishes_request_as_invite_expired() {
    let (controller, store, request, checkpoint) = unaccepted_resubmit_fixture().await;
    let epoch = controller.lock().unwrap().operation_epoch;
    let view = resubmit_unaccepted_vault_request(
        &controller,
        &store,
        epoch,
        ORIGIN,
        request,
        &checkpoint,
        |_| async {
            Err::<String, _>(BridgeError::new(
                "invite_invalid",
                "This invite is no longer valid.",
            ))
        },
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(view.stage, "invite_expired");
    assert!(store
        .get(&vault_request_checkpoint_key(ORIGIN))
        .unwrap()
        .is_none_or(|bytes| bytes.is_empty()));
    assert!(controller
        .lock()
        .unwrap()
        .client
        .as_ref()
        .unwrap()
        .pending_vault_request()
        .is_none());
}

#[tokio::test]
async fn stale_definitive_rejection_preserves_a_newer_pending_request() {
    let (controller, store, request, checkpoint) = unaccepted_resubmit_fixture().await;
    let epoch = controller.lock().unwrap().operation_epoch;
    let old_request_id = controller
        .lock()
        .unwrap()
        .client
        .as_ref()
        .unwrap()
        .pending_vault_request()
        .unwrap()
        .1;
    let (newer_controller, _, _, _) = unaccepted_resubmit_fixture().await;
    let newer_client = newer_controller.lock().unwrap().client.take().unwrap();
    let newer_request_id = newer_client.pending_vault_request().unwrap().1;
    let newer_checkpoint = newer_client.checkpoint().unwrap();
    assert_ne!(newer_request_id, old_request_id);

    let view = resubmit_unaccepted_vault_request(
        &controller,
        &store,
        epoch,
        ORIGIN,
        request,
        &checkpoint,
        |_| async {
            // A cancel followed by a new begin advances the epoch and installs a newer request.
            {
                let mut guard = controller.lock().unwrap();
                guard.operation_epoch = guard.operation_epoch.wrapping_add(1);
                guard.vault_request_state = Some("pending".into());
                guard.client = Some(newer_client);
            }
            store
                .set(&vault_request_checkpoint_key(ORIGIN), &newer_checkpoint)
                .unwrap();
            Err::<String, _>(BridgeError::new(
                "invite_invalid",
                "This invite is no longer valid.",
            ))
        },
    )
    .await
    .unwrap()
    .unwrap();

    assert_ne!(view.stage, "invite_expired");
    let guard = controller.lock().unwrap();
    assert_eq!(guard.vault_request_state.as_deref(), Some("pending"));
    assert_eq!(
        guard
            .client
            .as_ref()
            .unwrap()
            .pending_vault_request()
            .map(|pending| pending.1),
        Some(newer_request_id)
    );
    drop(guard);
    assert_eq!(
        store
            .get(&vault_request_checkpoint_key(ORIGIN))
            .unwrap()
            .map(|bytes| bytes.to_vec()),
        Some(newer_checkpoint)
    );
}

#[tokio::test]
async fn transient_resubmit_failure_keeps_the_pending_checkpoint_for_retry() {
    for code in ["offline", "server-rejected"] {
        let (controller, store, request, checkpoint) = unaccepted_resubmit_fixture().await;
        let epoch = controller.lock().unwrap().operation_epoch;
        let error = resubmit_unaccepted_vault_request(
            &controller,
            &store,
            epoch,
            ORIGIN,
            request,
            &checkpoint,
            |_| async move { Err::<String, _>(BridgeError::new(code, "transient")) },
        )
        .await
        .err()
        .unwrap();

        assert_eq!(error.code, code);
        assert!(store
            .get(&vault_request_checkpoint_key(ORIGIN))
            .unwrap()
            .is_some_and(|bytes| !bytes.is_empty()));
        let guard = controller.lock().unwrap();
        assert_eq!(guard.vault_request_state.as_deref(), Some("pending"));
        assert!(guard
            .client
            .as_ref()
            .unwrap()
            .pending_vault_request()
            .is_some());
    }
}

#[test]
fn protected_enrollment_keys_keep_their_persisted_names() {
    assert_eq!(
        owner_secret_key(ORIGIN),
        "enrollment-owner-secret:v1:d5ca8d7b1a8a2610f5310eebf9c920f2a92cf20c9b884dd7d725040a3648b4e0"
    );
    assert_eq!(
        vault_secret_key(ORIGIN),
        "enrollment-vault-secret:v1:d5ca8d7b1a8a2610f5310eebf9c920f2a92cf20c9b884dd7d725040a3648b4e0"
    );
    assert_eq!(
        vault_request_checkpoint_key(ORIGIN),
        "enrollment-vault-request:v1:d5ca8d7b1a8a2610f5310eebf9c920f2a92cf20c9b884dd7d725040a3648b4e0"
    );
}

#[test]
fn vault_request_checkpoint_key_is_origin_specific_and_nonrevealing() {
    let first = vault_request_checkpoint_key(ORIGIN);
    let second = vault_request_checkpoint_key("https://other.example");
    assert_ne!(first, second);
    assert!(!first.contains("community.example"));
    assert!(first.starts_with(VAULT_REQUEST_CHECKPOINT_PREFIX));
}

#[test]
fn restored_unaccepted_request_reuses_the_exact_submission_until_accepted() {
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    let first = client
        .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
        .unwrap();
    let restored = EnrollmentClient::restore(client.checkpoint().unwrap()).unwrap();
    assert!(!restored.vault_request_accepted());
    let mut restored = restored;
    let replay = restored
        .begin_vault_request(ORIGIN.into(), String::new(), String::new())
        .unwrap();
    assert_eq!(first, replay);
}

#[test]
fn accepted_checkpoint_retains_prepared_creation_material_for_replay() {
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, DEVICE_NAME.into()).unwrap();
    client
        .begin_vault_request(ORIGIN.into(), "A".repeat(43), "Taylor".into())
        .unwrap();
    let (_, request_id, _) = client.pending_vault_request().unwrap();
    client
        .accept_vault_request_created(format!(
            "{{\"request_id\":\"{request_id}\",\"expires_in_seconds\":60}}"
        ))
        .unwrap();
    client
        .create_vault_request(
            "taylor".into(),
            "password long enough".into(),
            RECOVERY_SECRET.into(),
        )
        .unwrap();
    let restored = EnrollmentClient::restore(client.checkpoint().unwrap()).unwrap();
    assert!(restored.vault_request_accepted());
    assert!(restored.has_prepared_owner_material());
}

#[test]
fn existing_device_rediscovery_keeps_the_client_and_credential() {
    let mut controller = unclaimed_controller().into_inner().unwrap();
    let before = controller.client.as_ref().unwrap().checkpoint().unwrap();
    let info = controller.info.clone().unwrap();

    apply_discovery(
        &mut controller,
        ORIGIN.into(),
        info,
        Some(EnrollmentRole::Device),
        None,
        DiscoveryState {
            resumed_pending: false,
            has_gateway: None,
            new_identity: false,
        },
    );

    assert_eq!(
        controller.client.as_ref().unwrap().checkpoint().unwrap(),
        before,
        "re-discovering an existing device must not replace its client"
    );
    let view = controller.view();
    assert_eq!(view.stage, "ready");
    assert_eq!(view.owner, Some(false));
    assert!(!controller.owner_resume);
}

#[test]
fn existing_device_discovery_on_another_origin_drops_the_stale_client() {
    let mut controller = unclaimed_controller().into_inner().unwrap();
    let info = controller.info.clone().unwrap();

    apply_discovery(
        &mut controller,
        "https://other.example".into(),
        info,
        Some(EnrollmentRole::Device),
        None,
        DiscoveryState {
            resumed_pending: false,
            has_gateway: None,
            new_identity: false,
        },
    );

    assert!(controller.client.is_none());
    assert!(controller.ready);
    assert!(!controller.owner);
}

#[test]
fn gateway_presence_is_none_until_the_registry_is_known() {
    assert_eq!(known_gateway_presence((vec![], true)), Some(false));
    assert_eq!(
        known_gateway_presence((vec![gateway("gw-1", true, false)], true)),
        Some(true)
    );
    assert_eq!(known_gateway_presence((vec![], false)), None);
    assert_eq!(
        known_gateway_presence((vec![gateway("gw-1", true, false)], false)),
        None
    );
}

#[tokio::test]
async fn existing_identity_skips_an_active_binding_for_another_origin() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(CountingStore {
        reads: AtomicUsize::new(0),
    });
    let binding = active_binding();
    let state = state_with_active_binding(&root, store.clone(), &binding);

    assert!(existing_identity(&state, OTHER_ORIGIN)
        .await
        .unwrap()
        .is_none());
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
    assert!(!binding.data_dir(root.path()).exists());
    assert!(state.session.lock().await.is_none());
}

#[tokio::test]
async fn gateway_presence_skips_an_active_binding_for_another_origin() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(CountingStore {
        reads: AtomicUsize::new(0),
    });
    let binding = active_binding();
    let state = state_with_active_binding(&root, store.clone(), &binding);

    assert_eq!(gateway_presence(&state, OTHER_ORIGIN).await.unwrap(), None);
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
    assert!(!binding.data_dir(root.path()).exists());
    assert!(state.session.lock().await.is_none());
}

#[tokio::test]
async fn existing_identity_propagates_same_origin_secure_store_failures() {
    let root = tempfile::tempdir().unwrap();
    let binding = active_binding();
    let state = state_with_active_binding(&root, Arc::new(FailingStore), &binding);

    let error = existing_identity(&state, ORIGIN).await.err().unwrap();
    assert_eq!(error.code, "secure-store-unavailable");
}

#[test]
fn protected_saved_binding_lookup_distinguishes_a_fresh_native_identity() {
    let root = tempfile::tempdir().unwrap();
    let fresh = AppState::new(
        root.path().to_path_buf(),
        Arc::new(RecordingStore::default()),
        crate::tests::noop(),
    );
    assert!(!saved_identity_for_origin(&fresh, ORIGIN).unwrap());

    let binding = active_binding();
    let saved = state_with_active_binding(&root, Arc::new(RecordingStore::default()), &binding);
    assert!(saved_identity_for_origin(&saved, ORIGIN).unwrap());
}

#[test]
fn protected_saved_binding_lookup_fails_closed_when_secure_store_is_unavailable() {
    let root = tempfile::tempdir().unwrap();
    let binding = active_binding();
    let state = state_with_active_binding(&root, Arc::new(FailingStore), &binding);
    assert_eq!(
        saved_identity_for_origin(&state, ORIGIN).unwrap_err().code,
        "secure-store-unavailable"
    );
}

#[test]
fn prepared_claimant_retry_accepts_only_its_exact_installed_credential_and_database() {
    let store = MemoryStore::default();
    let root = tempfile::tempdir().unwrap();
    let binding = active_binding();
    let credential = ImportedCredential {
        version: 1,
        origin: binding.origin.clone(),
        vault_id: binding.vault_id.clone(),
        device_id: binding.device_id.clone(),
        device_token: crate::credentials::tests::TOKEN.into(),
    };
    crate::credentials::store_credential(&store, &credential).unwrap();
    std::fs::create_dir_all(binding.data_dir(root.path())).unwrap();
    std::fs::write(binding.database_path(root.path()), b"db").unwrap();
    assert!(
        prepared_target_retry_matches(&store, Some(&binding), &binding, &credential, true,)
            .unwrap()
    );

    let foreign = crate::credentials::Binding {
        device_id: uuid::Uuid::new_v4().to_string(),
        ..binding.clone()
    };
    assert!(
        !prepared_target_retry_matches(&store, Some(&foreign), &binding, &credential, true,)
            .unwrap()
    );
    assert!(
        !prepared_target_retry_matches(&store, Some(&binding), &binding, &credential, false,)
            .unwrap()
    );
}

#[tokio::test]
async fn gateway_presence_propagates_same_origin_secure_store_failures() {
    let root = tempfile::tempdir().unwrap();
    let binding = active_binding();
    let state = state_with_active_binding(&root, Arc::new(FailingStore), &binding);

    let error = gateway_presence(&state, ORIGIN).await.err().unwrap();
    assert_eq!(error.code, "secure-store-unavailable");
}

#[tokio::test]
async fn discovery_identity_treats_an_installed_revoked_binding_as_absent() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::default());
    let binding = active_binding();
    crate::credentials::store_credential(
        &*store,
        &crate::credentials::ImportedCredential {
            version: 1,
            origin: binding.origin.clone(),
            vault_id: binding.vault_id.clone(),
            device_id: binding.device_id.clone(),
            device_token: crate::credentials::tests::TOKEN.into(),
        },
    )
    .unwrap();
    let state = state_with_active_binding(&root, store, &binding);
    let session = state.session().await.unwrap().unwrap();
    session.set_status(|status| status.revoked = true);
    session.cancel.cancel();

    let (saved, existing, gateway) = discovery_identity(&state, ORIGIN).await.unwrap();

    assert!(saved);
    assert!(existing.is_none());
    assert_eq!(gateway, None);
}

#[test]
fn device_discovery_reports_gateway_presence_without_changing_role() {
    let mut controller = unclaimed_controller().into_inner().unwrap();
    let info = controller.info.clone().unwrap();

    apply_discovery(
        &mut controller,
        ORIGIN.into(),
        info,
        Some(EnrollmentRole::Device),
        None,
        DiscoveryState {
            resumed_pending: false,
            has_gateway: Some(true),
            new_identity: false,
        },
    );

    let view = controller.view();
    assert_eq!(view.has_gateway, Some(true));
    assert_eq!(view.owner, Some(false));
    assert_eq!(view.stage, "ready");
}

#[test]
fn discovery_view_exposes_only_authoritative_new_identity_claimant_signal() {
    let mut controller = unclaimed_controller().into_inner().unwrap();
    let info = controller.info.clone().unwrap();
    apply_discovery(
        &mut controller,
        ORIGIN.into(),
        info,
        None,
        None,
        DiscoveryState {
            resumed_pending: false,
            has_gateway: None,
            new_identity: true,
        },
    );
    let value = serde_json::to_value(controller.view()).unwrap();
    assert_eq!(value["newIdentity"], true);
    assert_eq!(value["canConnectComputer"], false);
}

#[test]
fn unknown_gateway_registry_stays_none_in_the_view() {
    let mut controller = ready_controller();
    set_identity_ready(&mut controller, Some(EnrollmentRole::Owner));
    controller.has_gateway = known_gateway_presence((vec![], false));
    assert_eq!(controller.view().has_gateway, None);
    assert_eq!(controller.view().owner, Some(true));

    controller.has_gateway = known_gateway_presence((vec![], true));
    assert_eq!(controller.view().has_gateway, Some(false));
}

#[tokio::test]
async fn hosted_account_headers_require_the_captured_canonical_destination() {
    let origin = crate::hosted::hosted_origin().unwrap();
    let store = Arc::new(MemoryStore::default());
    store
        .set(
            &format!("hosted-session:{origin}"),
            br#"{"account_id":"account","bearer":"account-session","expires_at_unix":18446744073709551615}"#,
        )
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let state = AppState::new(root.path().to_path_buf(), store, crate::tests::noop());
    {
        let mut controller = state.enrollment.lock().unwrap();
        controller.origin = Some(origin.clone());
        controller.info = Some(InstanceInfo {
            mode: DeploymentMode::Hosted,
            claimed: true,
            setup_required: false,
            password_auth: false,
            qr_pairing: false,
            shared_secret_pairing: false,
        });
    }

    let account = hosted_account_header(&state, &crate::hosted::HostedState::default(), &origin)
        .await
        .unwrap();
    assert_eq!(
        account.as_ref().map(|value| value.as_str()),
        Some("account-session")
    );
    assert_eq!(
        hosted_account_header(
            &state,
            &crate::hosted::HostedState::default(),
            "https://community.example",
        )
        .await
        .unwrap_err()
        .code,
        "origin-binding"
    );
}

#[tokio::test]
async fn device_request_binds_origin_and_never_attaches_an_account_header_elsewhere() {
    let origin = crate::hosted::hosted_origin().unwrap();
    let fixture = crate::tests::fixture_at(&origin);
    let session = crate::tests::open(&fixture, &fixture.binding, &[]);
    let header = peppy_hosted_api::attachments::ATTACHMENT_RETENTION_PROTOCOL_HEADER;
    let build = |session: &crate::session::Session| {
        device_request(
            session,
            &origin,
            http(&origin)
                .unwrap()
                .post(format!("{origin}/v1/attachments/probe")),
            Some("account-session"),
        )
        .unwrap()
        .build()
        .unwrap()
    };

    let unsupported = build(&session);
    assert!(unsupported.headers().get(header).is_none());
    session
        .attachment_retention_supported
        .store(true, Ordering::Release);
    let supported = build(&session);
    assert_eq!(
        supported.headers().get(header).unwrap().to_str().unwrap(),
        peppy_hosted_api::attachments::ATTACHMENT_RETENTION_PROTOCOL_VERSION
    );
    for request in [&unsupported, &supported] {
        assert_eq!(request.url().origin().ascii_serialization(), origin);
        assert_eq!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("Bearer {}", crate::credentials::tests::TOKEN)
        );
        assert_eq!(
            request
                .headers()
                .get("Peppy-Account-Session")
                .unwrap()
                .to_str()
                .unwrap(),
            "account-session"
        );
    }

    let community_origin = "https://community.example";
    let community_fixture = crate::tests::fixture_at(community_origin);
    let community_session = crate::tests::open(&community_fixture, &community_fixture.binding, &[]);
    let rejected = device_request(
        &community_session,
        community_origin,
        http(community_origin)
            .unwrap()
            .post(format!("{community_origin}/v1/attachments/probe")),
        Some("account-session"),
    )
    .err()
    .unwrap();
    assert_eq!(rejected.code, "origin-binding");
}

#[tokio::test]
async fn captured_community_phone_operations_reject_a_hosted_switchback_before_http() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let community_origin = format!("http://{}", listener.local_addr().unwrap());
    let request = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 4096];
        let read = socket.read(&mut buffer).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}")
            .await
            .unwrap();
        String::from_utf8(buffer[..read].to_vec()).unwrap()
    });
    let community_fixture = crate::tests::fixture_at(&community_origin);
    let community_session = Arc::new(crate::tests::open(
        &community_fixture,
        &community_fixture.binding,
        &[],
    ));
    let hosted_origin = crate::hosted::hosted_origin().unwrap();
    let hosted_fixture = crate::tests::fixture_at(&hosted_origin);
    let hosted_session = Arc::new(crate::tests::open(
        &hosted_fixture,
        &hosted_fixture.binding,
        &[],
    ));
    let store = Arc::new(MemoryStore::default());
    store
        .set(
            &format!("hosted-session:{hosted_origin}"),
            br#"{"account_id":"account","bearer":"account-session","expires_at_unix":18446744073709551615}"#,
        )
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let state = AppState::new(root.path().to_path_buf(), store, crate::tests::noop());
    let invitation_id = uuid::Uuid::new_v4();
    let mut client = EnrollmentClient::for_existing_owner(
        hosted_origin.clone(),
        ClientKind::Desktop,
        DEVICE_NAME.into(),
        hosted_fixture.profile.clone(),
        hosted_fixture.header.clone(),
    )
    .unwrap();
    let create_request = client
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    client
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id,
                expires_in_seconds: 60,
            })
            .unwrap(),
        )
        .unwrap();
    {
        let mut controller = state.enrollment.lock().unwrap();
        controller.origin = Some(hosted_origin.clone());
        controller.info = Some(InstanceInfo {
            mode: DeploymentMode::Hosted,
            claimed: true,
            setup_required: false,
            password_auth: false,
            qr_pairing: false,
            shared_secret_pairing: false,
        });
        controller.client = Some(client);
        controller.invitation_id = Some(invitation_id);
        controller.invitation = Some(invitation_status(EnrollmentState::Waiting, 60));
        controller.invitation_method = Some(EnrollmentMethod::Transfer);
    }
    let hosted = crate::hosted::HostedState::default();

    for operation in ["create", "status", "cancel"] {
        state
            .update_config(|config| {
                config.origin = Some(community_fixture.binding.origin.clone());
                config.remember(&community_fixture.binding);
                config.active = Some(community_fixture.binding.clone());
            })
            .unwrap();
        *state.session.lock().await = Some(community_session.clone());
        let captured = state.require_session().await.unwrap();

        state
            .update_config(|config| {
                config.origin = Some(hosted_fixture.binding.origin.clone());
                config.remember(&hosted_fixture.binding);
                config.active = Some(hosted_fixture.binding.clone());
            })
            .unwrap();
        *state.session.lock().await = Some(hosted_session.clone());

        let error = match operation {
            "create" => {
                send_phone_invitation_request(&state, &hosted, captured, create_request.clone())
                    .await
                    .map(|_| ())
            }
            "status" => {
                refresh_invitation_with_session(&state, &hosted, captured, invitation_id).await
            }
            "cancel" => {
                cancel_phone_invitation_with_session(&state, &hosted, captured, invitation_id).await
            }
            _ => unreachable!(),
        }
        .unwrap_err();
        assert_eq!(error.code, "origin-binding", "{operation}");
        assert_eq!(
            error.message, "The enrollment destination changed before account authorization.",
            "{operation} must authorize the captured destination"
        );
    }

    let captured = community_session;
    {
        let mut controller = state.enrollment.lock().unwrap();
        controller.origin = Some(community_origin.clone());
        controller.info.as_mut().unwrap().mode = DeploymentMode::Community;
    }
    state
        .update_config(|config| {
            config.origin = Some(community_fixture.binding.origin.clone());
            config.active = Some(community_fixture.binding.clone());
        })
        .unwrap();
    *state.session.lock().await = Some(captured.clone());
    cancel_phone_invitation_with_session(&state, &hosted, captured, invitation_id)
        .await
        .unwrap();
    assert!(!request
        .await
        .unwrap()
        .to_ascii_lowercase()
        .contains("peppy-account-session:"));
}
