use super::*;
use std::future::Future;
use tauri::State;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct PromoteOwnerOutcome {
    pub outcome: &'static str,
}

async fn promote_owner_core<U, UF, S, P, PF>(
    phrase: Option<Zeroizing<String>>,
    unlock: U,
    save: S,
    post: P,
) -> BridgeResult<PromoteOwnerOutcome>
where
    U: FnOnce(Zeroizing<String>) -> UF,
    UF: Future<Output = BridgeResult<()>>,
    S: FnOnce(&str) -> BridgeResult<()>,
    P: FnOnce(Zeroizing<String>) -> PF,
    PF: Future<Output = BridgeResult<bool>>,
{
    let Some(phrase) = phrase else {
        return Ok(PromoteOwnerOutcome {
            outcome: "cancelled",
        });
    };
    unlock(phrase.clone()).await?;
    save(&phrase)?;
    let already_owner = post(phrase).await?;
    Ok(PromoteOwnerOutcome {
        outcome: if already_owner {
            "already_owner"
        } else {
            "promoted"
        },
    })
}

fn promotion_error(body: &[u8], hosted: bool) -> BridgeError {
    let code = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("code")
                .and_then(|code| code.as_str())
                .map(str::to_owned)
        });
    let code = match code.as_deref() {
        Some("operation_not_permitted") => "operation_not_permitted",
        Some("promotion_limited") => "promotion_limited",
        Some("device_not_eligible") => "device_not_eligible",
        Some("stale_device_epoch") => "stale_device_epoch",
        Some("invalid_admission_proof") => "invalid_admission_proof",
        Some("admission_key_unavailable") => "admission_key_unavailable",
        Some("invalid_promotion_request") => "invalid_promotion_request",
        Some("foreign_vault") => "foreign_vault",
        Some("invalid_bearer") => "invalid_bearer",
        Some("enrollment_unauthorized") if hosted => "hosted-session-required",
        Some("enrollment_unauthorized") => "enrollment_unauthorized",
        _ => "server-rejected",
    };
    BridgeError::new(code, "The server rejected owner promotion.")
}

fn promotion_status_ok(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::OK
}

async fn promotion_account_header(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
    origin: &str,
) -> BridgeResult<(bool, Option<Zeroizing<String>>)> {
    let configured_hosted = {
        let controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        controller.origin.as_deref() == Some(origin)
            && controller
                .info
                .as_ref()
                .is_some_and(|info| info.mode == DeploymentMode::Hosted)
    };
    let is_hosted =
        configured_hosted || crate::hosted::hosted_origin().ok().as_deref() == Some(origin);
    if is_hosted {
        Ok((
            true,
            Some(crate::hosted::enrollment_account_session(state, hosted, origin).await?),
        ))
    } else {
        Ok((false, None))
    }
}

fn reconcile_promoted_controller(
    enrollment: &std::sync::Mutex<Controller>,
    origin: &str,
) -> BridgeResult<()> {
    let mut controller = enrollment.lock().map_err(|_| BridgeError::host_state())?;
    if controller.origin.is_none() || controller.origin.as_deref() == Some(origin) {
        if !controller.owner || controller.origin.is_none() {
            controller.client = None;
        }
        controller.origin = Some(origin.to_owned());
        controller.owner = true;
        controller.ready = true;
    }
    Ok(())
}

#[tauri::command]
pub async fn enrollment_promote_owner(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<PromoteOwnerOutcome> {
    let operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let vault = crate::fetch_vault(
        &session.api,
        &session.binding.vault_id,
        &session.binding.device_id,
    )
    .await?;
    session.set_status(|status| status.owner_promotion_supported = vault.owner_promotion);
    let (profile, header) = crate::vault_header(&vault)?;
    if !vault.owner_promotion {
        return Err(BridgeError::new(
            "unsupported",
            "This server does not support owner promotion.",
        ));
    }
    let phrase = dialogs::passphrase(&app, PassphrasePurpose::PromoteOwner).await?;
    let current = state.require_session_admitted(&operation).await?;
    if !std::sync::Arc::ptr_eq(&session, &current) {
        return Err(BridgeError::no_session());
    }
    let vault_id =
        uuid::Uuid::parse_str(&session.binding.vault_id).map_err(|_| BridgeError::host_state())?;
    let device_id =
        uuid::Uuid::parse_str(&session.binding.device_id).map_err(|_| BridgeError::host_state())?;
    let unlock_client = session.client.clone();
    let unlock_profile = profile.clone();
    let unlock_header = header.clone();
    let origin = session.binding.origin.clone();
    let session_ref = &session;
    let origin_ref = &origin;
    let state_ref = &state;
    let hosted_ref = &hosted;
    let result = promote_owner_core(
        phrase,
        move |phrase| async move {
            crate::sync::blocking(move || {
                unlock_client
                    .unlock(&unlock_profile, &unlock_header, &phrase)
                    .map_err(|error| match error {
                        peppy_client_core::Error::WrongPassphrase
                        | peppy_client_core::Error::InvalidPassphrase => BridgeError::new(
                            "wrong-passphrase",
                            "The Vault key phrase did not unlock this vault.",
                        ),
                        other => crate::credentials::stale_profile_error(other),
                    })
            })
            .await
        },
        |phrase| {
            save_verified_vault_secret_if_empty(
                &*state.store,
                &session.binding.vault_secret_account(),
                phrase,
            )
        },
        |phrase| async move {
            let request_origin = origin_ref.to_owned();
            let bearer = Zeroizing::new(session_ref.api.bearer().to_owned());
            let request = crate::sync::blocking(move || {
                peppy_hosted_client::newenrollment::promote_owner_request(
                    &request_origin,
                    vault_id,
                    device_id,
                    &profile,
                    &header,
                    &bearer,
                    &phrase,
                )
                .map_err(|_| {
                    BridgeError::new("profile-mismatch", "Could not prepare owner promotion.")
                })
            })
            .await?;
            let (is_hosted, account) =
                promotion_account_header(state_ref, hosted_ref, origin_ref).await?;
            let call = http(origin_ref)?
                .post(format!(
                    "{origin_ref}{}",
                    enrollment::routes::ENROLLMENT_PROMOTE_OWNER
                ))
                .header("content-type", "application/json")
                .body(request);
            let call = device_request(
                session_ref,
                origin_ref,
                call,
                account.as_deref().map(|s| s.as_str()),
            )?;
            let response = call
                .send()
                .await
                .map_err(|_| BridgeError::new("offline", "The server is unreachable."))?;
            if !promotion_status_ok(response.status()) {
                let body = read_bounded(response, MAX_ERROR_BODY_BYTES).await?;
                return Err(promotion_error(&body, is_hosted));
            }
            let body = read_bounded(response, MAX_JSON_BYTES).await?;
            let body = std::str::from_utf8(&body).map_err(|_| enrollment_error())?;
            let verified = peppy_hosted_client::newenrollment::verify_promote_owner_response(
                body, vault_id, device_id,
            )
            .map_err(|_| enrollment_error())?;
            Ok(verified.already_owner)
        },
    )
    .await?;
    if result.outcome != "cancelled" {
        let current = state.require_session_admitted(&operation).await?;
        if !std::sync::Arc::ptr_eq(&session, &current) {
            return Err(BridgeError::no_session());
        }
        session.set_status(|status| status.device_role = Some("owner".into()));
        reconcile_promoted_controller(&state.enrollment, &origin)?;
        let _ = crate::sync::refresh_gateways(&session).await;
        session.notify();
        session.notify_live_context_changed();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn signed_promotion_request_binds_the_device_and_credential() {
        use peppy_crypto::enrollment::{
            derive_admission_keypair, verify_admission_signature, EnrollmentContext,
            EnrollmentPurpose, EnrollmentRole,
        };
        use sha2::Digest;
        let vault_id = uuid::Uuid::new_v4();
        let device_id = uuid::Uuid::new_v4();
        let profile = peppy_crypto::KeyProfile::new(vault_id, 1).unwrap();
        let phrase = "alpha bravo charlie delta echo foxtrot";
        let root = peppy_crypto::derive_root_key(phrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        let token = "ab".repeat(48);
        let request = peppy_hosted_client::newenrollment::promote_owner_request(
            "https://community.example",
            vault_id,
            device_id,
            &profile,
            &header,
            &token,
            phrase,
        )
        .unwrap();
        let request: peppy_hosted_api::enrollment::PromoteOwnerRequest =
            serde_json::from_str(&request).unwrap();
        assert_eq!(request.key_epoch, profile.key_epoch);
        assert_eq!(request.profile_fingerprint, profile.fingerprint().unwrap());
        let (fingerprint, signature) = request.validate().unwrap();
        let context = EnrollmentContext {
            purpose: EnrollmentPurpose::OwnerPromotion,
            canonical_origin: "https://community.example".into(),
            vault_id,
            fingerprint,
            key_epoch: profile.key_epoch,
            enrollment_id: uuid::Uuid::nil(),
            server_nonce: [0; 32],
            owner_transfer_public_key: [0; 32],
            recipient_transfer_public_key: [0; 32],
            recipient_signing_public_key: [0; 32],
            device_id,
            credential_digest: Sha256::digest(token.as_bytes()).into(),
            role: EnrollmentRole::Owner,
        };
        assert!(verify_admission_signature(
            &derive_admission_keypair(&root).unwrap().public_key(),
            &context,
            &signature
        )
        .unwrap());
    }

    #[tokio::test]
    async fn hosted_cold_start_requires_and_loads_account_session() {
        let root = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::secure_store::MemoryStore::default());
        let state = AppState::new(
            root.path().to_path_buf(),
            store.clone(),
            crate::tests::noop(),
        );
        let hosted = crate::hosted::HostedState::default();
        let origin = crate::hosted::hosted_origin().unwrap();
        assert!(state.enrollment.lock().unwrap().info.is_none());
        assert_eq!(
            promotion_account_header(&state, &hosted, &origin)
                .await
                .unwrap_err()
                .code,
            "hosted-session-required"
        );
        let expired = serde_json::json!({"account_id": uuid::Uuid::new_v4().to_string(), "bearer":"expired", "expires_at_unix": 1});
        store
            .set(
                &format!("hosted-session:{origin}"),
                &serde_json::to_vec(&expired).unwrap(),
            )
            .unwrap();
        assert_eq!(
            promotion_account_header(&state, &hosted, &origin)
                .await
                .unwrap_err()
                .code,
            "hosted-session-required"
        );
        let hosted = crate::hosted::HostedState::default();
        let session = serde_json::json!({"account_id": uuid::Uuid::new_v4().to_string(), "bearer":"account-session", "expires_at_unix": u64::MAX});
        store
            .set(
                &format!("hosted-session:{origin}"),
                &serde_json::to_vec(&session).unwrap(),
            )
            .unwrap();
        let (is_hosted, account) = promotion_account_header(&state, &hosted, &origin)
            .await
            .unwrap();
        assert!(is_hosted);
        assert_eq!(account.unwrap().as_str(), "account-session");
        let (is_hosted, account) =
            promotion_account_header(&state, &hosted, "https://community.example")
                .await
                .unwrap();
        assert!(!is_hosted);
        assert!(account.is_none());
    }

    #[test]
    fn reconciliation_initializes_a_cold_start_controller() {
        let controller = std::sync::Mutex::new(Controller::default());
        reconcile_promoted_controller(&controller, "https://community.example").unwrap();
        let state = controller.lock().unwrap();
        assert_eq!(state.origin.as_deref(), Some("https://community.example"));
        assert!(state.ready);
        assert!(state.owner);
        assert!(state.client.is_none());
    }

    #[test]
    fn reconciliation_only_resets_non_owner_client_for_matching_origin() {
        let origin = "https://community.example";
        let controller = std::sync::Mutex::new(Controller {
            origin: Some(origin.into()),
            client: Some(
                EnrollmentClient::new(origin.into(), ClientKind::Desktop, DEVICE_NAME.into())
                    .unwrap(),
            ),
            ..Controller::default()
        });
        reconcile_promoted_controller(&controller, "https://other.example").unwrap();
        {
            let state = controller.lock().unwrap();
            assert!(!state.owner);
            assert!(!state.ready);
            assert!(state.client.is_some());
        }
        reconcile_promoted_controller(&controller, origin).unwrap();
        let state = controller.lock().unwrap();
        assert!(state.owner);
        assert!(state.ready);
        assert!(state.client.is_none());
    }

    #[test]
    fn promotion_requires_exact_ok_status() {
        assert!(promotion_status_ok(reqwest::StatusCode::OK));
        assert!(!promotion_status_ok(reqwest::StatusCode::ACCEPTED));
        assert!(!promotion_status_ok(reqwest::StatusCode::NO_CONTENT));
    }

    struct FailingStore {
        fail_read: bool,
    }

    impl SecretStore for FailingStore {
        fn get(&self, _: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            if self.fail_read {
                Err(BridgeError::new("secure-store-unavailable", "read failed"))
            } else {
                Ok(None)
            }
        }

        fn set(&self, _: &str, _: &[u8]) -> BridgeResult<()> {
            Err(BridgeError::new("secure-store-unavailable", "write failed"))
        }
    }

    #[tokio::test]
    async fn secure_store_read_and_write_failures_prevent_submit() {
        for fail_read in [true, false] {
            let store = FailingStore { fail_read };
            let result = promote_owner_core(
                Some(Zeroizing::new("verified phrase".into())),
                |_| async { Ok(()) },
                |phrase| save_verified_vault_secret_if_empty(&store, "binding", phrase),
                |_| async { panic!("storage failure must prevent submission") },
            )
            .await;
            assert_eq!(result.unwrap_err().code, "secure-store-unavailable");
        }
    }

    #[tokio::test]
    async fn saved_secret_survives_rejection_and_existing_secret_is_preserved() {
        for code in ["operation_not_permitted", "offline", "device_not_eligible"] {
            let store = crate::secure_store::MemoryStore::default();
            let result = promote_owner_core(
                Some(Zeroizing::new("verified phrase".into())),
                |_| async { Ok(()) },
                |phrase| save_verified_vault_secret_if_empty(&store, "binding", phrase),
                |_| async { Err(BridgeError::new(code, "rejected")) },
            )
            .await;
            assert_eq!(result.unwrap_err().code, code);
            assert_eq!(
                &**store.get("binding").unwrap().unwrap(),
                b"verified phrase"
            );
        }
        for already in [false, true] {
            let store = crate::secure_store::MemoryStore::default();
            store.set("binding", b"existing").unwrap();
            let result = promote_owner_core(
                Some(Zeroizing::new("verified phrase".into())),
                |_| async { Ok(()) },
                |phrase| save_verified_vault_secret_if_empty(&store, "binding", phrase),
                |_| async { Ok(already) },
            )
            .await
            .unwrap();
            assert_eq!(
                result.outcome,
                if already { "already_owner" } else { "promoted" }
            );
            assert_eq!(&**store.get("binding").unwrap().unwrap(), b"existing");
        }
    }

    #[tokio::test]
    async fn cancel_never_unlocks_saves_or_posts() {
        let result = promote_owner_core(
            None,
            |_| async { panic!("unlock") },
            |_| panic!("save"),
            |_| async { panic!("post") },
        )
        .await
        .unwrap();
        assert_eq!(result.outcome, "cancelled");
    }

    #[tokio::test]
    async fn unlock_and_store_failures_stop_before_post() {
        let posted = Cell::new(false);
        let phrase = || Some(Zeroizing::new("phrase".to_owned()));
        let result = promote_owner_core(
            phrase(),
            |_| async { Err(BridgeError::new("wrong-passphrase", "wrong")) },
            |_| panic!("save"),
            |_| async {
                posted.set(true);
                Ok(false)
            },
        )
        .await;
        assert_eq!(result.unwrap_err().code, "wrong-passphrase");
        let result = promote_owner_core(
            phrase(),
            |_| async { Ok(()) },
            |_| Err(BridgeError::new("secure-store-unavailable", "unavailable")),
            |_| async {
                posted.set(true);
                Ok(false)
            },
        )
        .await;
        assert_eq!(result.unwrap_err().code, "secure-store-unavailable");
        assert!(!posted.get());
    }

    #[tokio::test]
    async fn saved_before_post_and_server_error_preserves_secret() {
        let saved = Cell::new(false);
        for code in ["operation_not_permitted", "offline", "device_not_eligible"] {
            saved.set(false);
            let result = promote_owner_core(
                Some(Zeroizing::new("phrase".into())),
                |_| async { Ok(()) },
                |_| {
                    saved.set(true);
                    Ok(())
                },
                |_| async {
                    assert!(saved.get());
                    Err(BridgeError::new(code, "failed"))
                },
            )
            .await;
            assert_eq!(result.unwrap_err().code, code);
            assert!(saved.get());
        }
        for (already, expected) in [(false, "promoted"), (true, "already_owner")] {
            let result = promote_owner_core(
                Some(Zeroizing::new("phrase".into())),
                |_| async { Ok(()) },
                |_| Ok(()),
                |_| async { Ok(already) },
            )
            .await
            .unwrap();
            assert_eq!(result.outcome, expected);
        }
    }

    #[test]
    fn server_error_codes_are_preserved() {
        assert_eq!(
            promotion_error(br#"{"code":"enrollment_unauthorized"}"#, true).code,
            "hosted-session-required"
        );
        assert_eq!(
            promotion_error(br#"{"code":"promotion_limited"}"#, false).code,
            "promotion_limited"
        );
    }

    #[test]
    fn vault_capability_defaults_off() {
        let value = serde_json::json!({"vault_id":"v","device_id":"d","public_key_profile":{},"encrypted_vault_check_header":"","profile_fingerprint":""});
        let vault: crate::sync::VaultResponse = serde_json::from_value(value.clone()).unwrap();
        assert!(!vault.owner_promotion);
        let mut value = value;
        value["owner_promotion"] = true.into();
        let vault: crate::sync::VaultResponse = serde_json::from_value(value).unwrap();
        assert!(vault.owner_promotion);
    }
}
