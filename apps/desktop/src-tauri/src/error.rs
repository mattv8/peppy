//! Typed IPC errors. Messages are fixed, human-readable strings; they never echo credential
//! contents, server bodies, filesystem paths or key material.
use peppy_client_core::Error as CoreError;
use serde::Serialize;
use std::num::NonZeroU64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeError {
    pub code: &'static str,
    pub message: String,
    /// The stored draft revision when it is known to differ from the caller's, so the UI can
    /// continue without a stale-revision conflict.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_revision"
    )]
    pub current_revision: Option<u64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_revision"
    )]
    pub submitted_revision: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
}

impl BridgeError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            current_revision: None,
            submitted_revision: None,
            conversation_id: None,
            draft_id: None,
        }
    }
    pub fn with_revision(mut self, revision: u64) -> Self {
        self.current_revision = Some(revision);
        self
    }
    pub fn with_submitted_revision(mut self, revision: u64) -> Self {
        self.submitted_revision = NonZeroU64::new(revision);
        self
    }
    pub fn with_draft_identity(
        mut self,
        draft_id: peppy_client_core::DraftId,
        conversation_id: peppy_client_core::ConversationId,
        revision: u64,
    ) -> Self {
        self.draft_id = Some(draft_id.to_string());
        self.conversation_id = Some(conversation_id.to_string());
        self.current_revision = Some(revision);
        self
    }
    pub fn host_state() -> Self {
        Self::new("host-state", "Native state is unavailable.")
    }
    pub fn no_session() -> Self {
        Self::new(
            "credentials-required",
            "Import a device credential for the configured server first.",
        )
    }
}

fn serialize_revision<T: std::fmt::Display, S: serde::Serializer>(
    revision: &Option<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match revision {
        Some(revision) => serializer.collect_str(revision),
        None => serializer.serialize_none(),
    }
}

pub type BridgeResult<T> = Result<T, BridgeError>;

/// Maps client-core errors to stable UI codes. Every core message is a static string, so
/// forwarding `InvalidRequest` text cannot leak secrets.
pub fn core_error(error: CoreError) -> BridgeError {
    let fault = peppy_client_core::take_database_fault();
    match error {
        CoreError::Database => {
            crate::diagnostics::record_database_fault(fault);
            BridgeError::new("core", CoreError::Database.to_string())
        }
        CoreError::WrongPassphrase | CoreError::InvalidPassphrase => {
            BridgeError::new("unlock-failed", "The passphrase did not unlock this vault. No local data was changed.")
        }
        CoreError::StaleDraft { current_revision } => BridgeError::new(
            "stale-draft",
            format!("The draft changed elsewhere (current revision {current_revision}); both versions were kept."),
        )
        .with_revision(current_revision),
        CoreError::DraftClearedBySend { current_revision } => BridgeError::new(
            "draft-cleared-by-send",
            "This draft was cleared by a completed send.",
        )
        .with_revision(current_revision),
        CoreError::DraftMoved { draft_id, conversation_id, current_revision } => BridgeError::new(
            "draft-moved",
            "The draft moved to another conversation.",
        )
        .with_draft_identity(draft_id, conversation_id, current_revision),
        CoreError::DraftNotDiscardable => BridgeError::new(
            "draft-not-discardable",
            "Only an empty recipientless draft can be deleted.",
        ),
        CoreError::RecipientlessDraftExists => BridgeError::new(
            "recipientless-draft-exists",
            "A recipientless draft already exists.",
        ),
        CoreError::DraftMergeOverflow => BridgeError::new(
            "draft-merge-overflow",
            "Combining these drafts would exceed a compose limit.",
        ),
        CoreError::NotFound => BridgeError::new("not-found", "The requested stored item was not found."),
        CoreError::WrongDatabaseKey => BridgeError::new(
            "database-key-mismatch",
            "The protected database key does not open the local database. Nothing was reset.",
        ),
        CoreError::IdentityMismatch => BridgeError::new(
            "credential-mismatch",
            "The local database belongs to a different vault or device. Nothing was reset.",
        ),
        CoreError::InvalidProfile => BridgeError::new(
            "profile-mismatch",
            "The server key profile does not match the profile pinned on this device.",
        ),
        CoreError::KeysUnavailable => BridgeError::new("locked", "Unlock sync before this operation."),
        CoreError::RecoveryPending => BridgeError::new(
            "update-in-progress",
            "Peppy is updating your messages. Try again when it finishes.",
        ),
        CoreError::SnapshotTooLarge => BridgeError::new(
            "snapshot-too-large",
            "This snapshot exceeds what this build can import.",
        ),
        CoreError::SendAgainNotAllowed => BridgeError::new(
            "invalid-request",
            "This message cannot be sent again.",
        ),
        CoreError::AlreadySentAgain => BridgeError::new(
            "already-sent-again",
            "This message was already sent again.",
        ),
        CoreError::SendAgainAttachmentsUnavailable => BridgeError::new(
            "attachments-unavailable",
            "The attachments for this message are not available on this device.",
        ),
        CoreError::InvalidRequest(reason) => BridgeError::new("invalid-request", format!("Request rejected: {reason}.")),
        CoreError::InvalidMedia => BridgeError::new(
            "attachment-invalid",
            "The attachment failed length, digest or decryption verification and was not installed.",
        ),
        CoreError::Storage => BridgeError::new("attachment-local", "Local attachment storage is unavailable."),
        CoreError::SnapshotMismatch => {
            BridgeError::new("resync-required", "History import was inconsistent; live state is unchanged.")
        }
        CoreError::Conflict => BridgeError::new("sync-conflict", "The server returned conflicting history; sync stopped."),
        other => BridgeError::new("core", other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submitted_revision_serializes_as_optional_decimal_string() {
        let error = BridgeError::new("draft-send-unconfirmed", "unknown");
        assert!(serde_json::to_value(&error)
            .unwrap()
            .get("submittedRevision")
            .is_none());
        assert!(
            serde_json::to_value(error.clone().with_submitted_revision(0))
                .unwrap()
                .get("submittedRevision")
                .is_none()
        );
        assert_eq!(
            serde_json::to_value(error.with_submitted_revision(u64::MAX)).unwrap()
                ["submittedRevision"],
            u64::MAX.to_string()
        );
        assert!(std::mem::size_of::<BridgeError>() < 128);
    }

    #[test]
    fn current_revision_serializes_as_optional_decimal_string_including_zero() {
        let error = BridgeError::new("stale-draft", "changed");
        assert!(serde_json::to_value(&error)
            .unwrap()
            .get("currentRevision")
            .is_none());
        assert_eq!(
            serde_json::to_value(error.clone().with_revision(0)).unwrap()["currentRevision"],
            "0"
        );
        assert_eq!(
            serde_json::to_value(error.with_revision(u64::MAX)).unwrap()["currentRevision"],
            u64::MAX.to_string()
        );
    }

    fn sqlite_open_failure() -> CoreError {
        let directory = tempfile::tempdir().unwrap();
        let config = peppy_client_core::ClientConfig {
            database_path: directory.path().to_owned(),
            vault_id: peppy_client_core::VaultId::new(),
            device_id: peppy_client_core::DeviceId::new(),
        };
        match peppy_client_core::Client::open(
            config,
            peppy_client_core::DatabaseKey::new(&[0; 32]).unwrap(),
        ) {
            Err(error) => error,
            Ok(_) => panic!("opening a directory as SQLite should fail"),
        }
    }

    #[test]
    fn database_error_records_last_sqlite_fault_without_changing_message() {
        use crate::diagnostics::*;
        peppy_client_core::take_database_fault();
        assert_eq!(sqlite_open_failure(), CoreError::Database);
        let expected = peppy_client_core::take_database_fault().unwrap();
        assert_eq!(
            expected.kind,
            peppy_client_core::DatabaseFaultKind::SqliteFailure
        );
        let guard = start_capture();
        let error = core_error(sqlite_open_failure());
        assert_eq!(error.code, "core");
        assert_eq!(error.message, "database unavailable or corrupt");
        let records = finish_capture(guard);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].0, EVENT_DATABASE_FAULT);
        let fields = &records[0].1;
        assert!(fields.contains(&(FIELD_REASON, expected.kind as i64)));
        assert!(fields.contains(&(
            FIELD_SQLITE_CODE,
            i64::from(expected.sqlite_extended_code.unwrap())
        )));
        assert!(fields.contains(&(FIELD_SITE, i64::from(expected.site))));
        assert!(fields.contains(&(FIELD_LINE, i64::from(expected.line))));
        assert!(fields
            .iter()
            .any(|(field, age)| *field == FIELD_AGE_MS && *age >= 0));
    }

    #[test]
    fn database_error_without_fault_and_other_errors_clear_faults() {
        use crate::diagnostics::*;
        peppy_client_core::take_database_fault();
        let guard = start_capture();
        core_error(CoreError::Database);
        assert_eq!(sqlite_open_failure(), CoreError::Database);
        core_error(CoreError::NotFound);
        core_error(CoreError::Database);
        assert_eq!(
            finish_capture(guard),
            vec![
                (EVENT_DATABASE_FAULT, vec![(FIELD_REASON, 0)]),
                (EVENT_DATABASE_FAULT, vec![(FIELD_REASON, 0)]),
            ]
        );
    }

    #[test]
    fn core_errors_map_to_stable_codes() {
        let cleared = core_error(CoreError::DraftClearedBySend {
            current_revision: 9,
        });
        assert_eq!(cleared.code, "draft-cleared-by-send");
        assert_eq!(cleared.current_revision, Some(9));
        let routed =
            crate::session::compose_error(peppy_desktop_api::compose::ComposeError::AfterRoute {
                source: CoreError::DraftClearedBySend {
                    current_revision: 9,
                },
                current_revision: 8,
            });
        assert_eq!(routed.code, "draft-cleared-by-send");
        assert_eq!(routed.current_revision, Some(9));
        let recovery = core_error(CoreError::RecoveryPending);
        assert_eq!(recovery.code, "update-in-progress");
        assert_eq!(
            recovery.message,
            "Peppy is updating your messages. Try again when it finishes."
        );
        assert_eq!(
            core_error(CoreError::StaleDraft {
                current_revision: 4
            })
            .code,
            "stale-draft"
        );
        assert_eq!(
            core_error(CoreError::WrongDatabaseKey).code,
            "database-key-mismatch"
        );
        assert_eq!(core_error(CoreError::KeysUnavailable).code, "locked");
        let moved = core_error(CoreError::DraftMoved {
            draft_id: peppy_client_core::DraftId::new(),
            conversation_id: peppy_client_core::ConversationId::new(),
            current_revision: 7,
        });
        assert_eq!(moved.code, "draft-moved");
        assert_eq!(moved.current_revision, Some(7));
        assert!(moved.draft_id.is_some() && moved.conversation_id.is_some());
    }
}
