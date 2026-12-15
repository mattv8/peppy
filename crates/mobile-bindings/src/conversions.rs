use super::*;

pub(super) fn native_rcs_read_attempt_decision(
    value: peppy_client_core::RcsReadAttemptDecision,
) -> NativeRcsReadAttemptDecision {
    match value {
        peppy_client_core::RcsReadAttemptDecision::Permit {
            google_conversation_id,
            accepted_latest_ids,
            attempt_token,
        } => NativeRcsReadAttemptDecision::Permit {
            google_conversation_id,
            accepted_latest_ids,
            attempt_token,
        },
        peppy_client_core::RcsReadAttemptDecision::Wait => NativeRcsReadAttemptDecision::Wait,
        peppy_client_core::RcsReadAttemptDecision::Dropped => NativeRcsReadAttemptDecision::Dropped,
    }
}

pub(super) fn rcs_read_outcome(value: NativeRcsReadOutcome) -> peppy_client_core::RcsReadOutcome {
    match value {
        NativeRcsReadOutcome::Marked => peppy_client_core::RcsReadOutcome::Marked,
        NativeRcsReadOutcome::AlreadyRead => peppy_client_core::RcsReadOutcome::AlreadyRead,
        NativeRcsReadOutcome::NotLatest => peppy_client_core::RcsReadOutcome::NotLatest,
        NativeRcsReadOutcome::NotLatestFromMe => peppy_client_core::RcsReadOutcome::NotLatestFromMe,
        NativeRcsReadOutcome::Rejected => peppy_client_core::RcsReadOutcome::Rejected,
        NativeRcsReadOutcome::Busy => peppy_client_core::RcsReadOutcome::Busy,
        NativeRcsReadOutcome::Unavailable => peppy_client_core::RcsReadOutcome::Unavailable,
        NativeRcsReadOutcome::OutcomeUnknown => peppy_client_core::RcsReadOutcome::OutcomeUnknown,
    }
}

pub(super) fn parse_id<T: FromStr>(value: &str) -> Result<T, MobileBindingsError> {
    value
        .parse()
        .map_err(|_| MobileBindingsError::InvalidRequest)
}

pub(super) fn parse_cursor(
    value: String,
) -> Result<peppy_client_core::Cursor, MobileBindingsError> {
    parse_canonical_u64(&value).map(peppy_client_core::Cursor)
}

pub(super) fn parse_canonical_u64(value: &str) -> Result<u64, MobileBindingsError> {
    let parsed = value
        .parse::<u64>()
        .map_err(|_| MobileBindingsError::InvalidRequest)?;
    if parsed.to_string() != value {
        return Err(MobileBindingsError::InvalidRequest);
    }
    Ok(parsed)
}

pub(super) fn hex_digest(value: &str) -> Result<[u8; 32], MobileBindingsError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(MobileBindingsError::InvalidRequest);
    }
    let mut digest = [0; 32];
    let (pairs, []) = value.as_bytes().as_chunks::<2>() else {
        return Err(MobileBindingsError::InvalidRequest);
    };
    for (index, pair) in pairs.iter().enumerate() {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or(MobileBindingsError::InvalidRequest)?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or(MobileBindingsError::InvalidRequest)?;
        digest[index] = ((high << 4) | low) as u8;
    }
    Ok(digest)
}

/// Stable host-facing names; these exact strings are part of the native contract.
pub(super) fn send_state_name(state: SendState) -> &'static str {
    match state {
        SendState::QueuedLocal => "QueuedLocal",
        SendState::AcceptedServer => "AcceptedServer",
        SendState::PersistedGateway => "PersistedGateway",
        SendState::AttemptRecorded => "AttemptRecorded",
        SendState::SubmittedToOs => "SubmittedToOs",
        SendState::Sent => "Sent",
        SendState::Delivered => "Delivered",
        SendState::FailedBeforeSubmission => "FailedBeforeSubmission",
        SendState::FailedConfirmed => "FailedConfirmed",
        SendState::OutcomeUnknown => "OutcomeUnknown",
    }
}

pub(super) fn reaction_refusal(reason: NativeReactionRefusal) -> ReactionRefusal {
    match reason {
        NativeReactionRefusal::Expired => ReactionRefusal::Expired,
        NativeReactionRefusal::MessageUnavailable => ReactionRefusal::MessageUnavailable,
        NativeReactionRefusal::NotRcs => ReactionRefusal::NotRcs,
        NativeReactionRefusal::LinkUnavailable => ReactionRefusal::LinkUnavailable,
        NativeReactionRefusal::Rejected => ReactionRefusal::Rejected,
        NativeReactionRefusal::Busy => ReactionRefusal::Busy,
        NativeReactionRefusal::InvalidEmoji => ReactionRefusal::InvalidEmoji,
    }
}

pub(super) fn group_member_change_refusal(
    reason: NativeGroupMemberChangeRefusal,
) -> peppy_client_core::GroupMemberChangeRefusal {
    use peppy_client_core::GroupMemberChangeRefusal as Core;
    match reason {
        NativeGroupMemberChangeRefusal::Expired => Core::Expired,
        NativeGroupMemberChangeRefusal::MembersChanged => Core::MembersChanged,
        NativeGroupMemberChangeRefusal::AlreadyMember => Core::AlreadyMember,
        NativeGroupMemberChangeRefusal::NotMember => Core::NotMember,
        NativeGroupMemberChangeRefusal::GroupUnavailable => Core::GroupUnavailable,
        NativeGroupMemberChangeRefusal::LinkUnavailable => Core::LinkUnavailable,
        NativeGroupMemberChangeRefusal::Rejected => Core::Rejected,
        NativeGroupMemberChangeRefusal::Busy => Core::Busy,
    }
}

pub(super) fn native_group_member_change_refusal(
    reason: peppy_client_core::GroupMemberChangeRefusal,
) -> NativeGroupMemberChangeRefusal {
    use peppy_client_core::GroupMemberChangeRefusal as Core;
    match reason {
        Core::Expired => NativeGroupMemberChangeRefusal::Expired,
        Core::MembersChanged => NativeGroupMemberChangeRefusal::MembersChanged,
        Core::AlreadyMember => NativeGroupMemberChangeRefusal::AlreadyMember,
        Core::NotMember => NativeGroupMemberChangeRefusal::NotMember,
        Core::GroupUnavailable => NativeGroupMemberChangeRefusal::GroupUnavailable,
        Core::LinkUnavailable => NativeGroupMemberChangeRefusal::LinkUnavailable,
        Core::Rejected => NativeGroupMemberChangeRefusal::Rejected,
        Core::Busy => NativeGroupMemberChangeRefusal::Busy,
    }
}

pub(super) fn native_group_member_change_job(
    job: peppy_client_core::GroupMemberChangeJob,
) -> NativeGroupMemberChangeJob {
    NativeGroupMemberChangeJob {
        request_id: job.request_id.to_string(),
        conversation_id: job.conversation_id.to_string(),
        google_conversation_id: job.google_conversation_id,
        action: match job.action {
            peppy_client_core::GroupMemberChangeAction::Add => NativeGroupMemberChangeAction::Add,
            peppy_client_core::GroupMemberChangeAction::Remove => {
                NativeGroupMemberChangeAction::Remove
            }
        },
        member: job.member,
        member_digest: job.member_digest,
    }
}

pub(super) fn group_name_change_refusal(
    reason: NativeGroupNameChangeRefusal,
) -> peppy_client_core::GroupNameChangeRefusal {
    use peppy_client_core::GroupNameChangeRefusal as Core;
    match reason {
        NativeGroupNameChangeRefusal::Expired => Core::Expired,
        NativeGroupNameChangeRefusal::GroupUnavailable => Core::GroupUnavailable,
        NativeGroupNameChangeRefusal::LinkUnavailable => Core::LinkUnavailable,
        NativeGroupNameChangeRefusal::Rejected => Core::Rejected,
        NativeGroupNameChangeRefusal::Busy => Core::Busy,
    }
}

pub(super) fn native_group_name_change_refusal(
    reason: peppy_client_core::GroupNameChangeRefusal,
) -> NativeGroupNameChangeRefusal {
    use peppy_client_core::GroupNameChangeRefusal as Core;
    match reason {
        Core::Expired => NativeGroupNameChangeRefusal::Expired,
        Core::GroupUnavailable => NativeGroupNameChangeRefusal::GroupUnavailable,
        Core::LinkUnavailable => NativeGroupNameChangeRefusal::LinkUnavailable,
        Core::Rejected => NativeGroupNameChangeRefusal::Rejected,
        Core::Busy => NativeGroupNameChangeRefusal::Busy,
    }
}

pub(super) fn native_group_name_change_job(
    job: peppy_client_core::GroupNameChangeJob,
) -> NativeGroupNameChangeJob {
    NativeGroupNameChangeJob {
        request_id: job.request_id.to_string(),
        conversation_id: job.conversation_id.to_string(),
        google_conversation_id: job.google_conversation_id,
        name: job.name,
    }
}

pub(super) fn native_reaction_refusal(reason: ReactionRefusal) -> NativeReactionRefusal {
    match reason {
        ReactionRefusal::Expired => NativeReactionRefusal::Expired,
        ReactionRefusal::MessageUnavailable => NativeReactionRefusal::MessageUnavailable,
        ReactionRefusal::NotRcs => NativeReactionRefusal::NotRcs,
        ReactionRefusal::LinkUnavailable => NativeReactionRefusal::LinkUnavailable,
        ReactionRefusal::Rejected => NativeReactionRefusal::Rejected,
        ReactionRefusal::Busy => NativeReactionRefusal::Busy,
        ReactionRefusal::InvalidEmoji => NativeReactionRefusal::InvalidEmoji,
    }
}

pub(super) fn native_reaction_attempt_decision(
    value: ReactionAttemptDecision,
) -> NativeReactionAttemptDecision {
    match value {
        ReactionAttemptDecision::Permit {
            request_id,
            google_conversation_id,
            google_message_id,
            action,
            emoji,
        } => NativeReactionAttemptDecision {
            permitted: true,
            request_id: Some(request_id.to_string()),
            google_conversation_id: Some(google_conversation_id),
            google_message_id: Some(google_message_id),
            action: Some(match action {
                ReactionAction::Add => NativeReactionAction::Add,
                ReactionAction::Switch => NativeReactionAction::Switch,
                ReactionAction::Remove => NativeReactionAction::Remove,
                ReactionAction::Noop => NativeReactionAction::Noop,
            }),
            emoji: Some(emoji),
            reason: None,
        },
        ReactionAttemptDecision::Refused { reason } => NativeReactionAttemptDecision {
            permitted: false,
            request_id: None,
            google_conversation_id: None,
            google_message_id: None,
            action: None,
            emoji: None,
            reason: Some(native_reaction_refusal(reason)),
        },
    }
}

/// Stable host-facing names; these exact strings are part of the native contract.
pub(super) fn quarantine_reason_name(reason: QuarantineReason) -> &'static str {
    match reason {
        QuarantineReason::MalformedEnvelope => "MalformedEnvelope",
        QuarantineReason::WrongVault => "WrongVault",
        QuarantineReason::EnvelopeConflict => "EnvelopeConflict",
        QuarantineReason::ProfileMismatch => "ProfileMismatch",
        QuarantineReason::AuthenticationFailed => "AuthenticationFailed",
        QuarantineReason::InvalidPayload => "InvalidPayload",
        QuarantineReason::PayloadConflict => "PayloadConflict",
    }
}

pub(super) fn notification_target(value: NativeNotificationTarget) -> NotificationTarget {
    NotificationTarget {
        source_device_id: value.source_device_id,
        notification_key: value.notification_key,
        lifetime: value.lifetime,
    }
}

pub(super) fn gateway_settings_view(settings: GatewaySettings) -> NativeGatewaySettings {
    NativeGatewaySettings {
        mirroring_enabled: settings.mirroring_enabled,
        mirroring_wifi_only: settings.mirroring_wifi_only,
        skip_silent: settings.skip_silent,
        sms_sync_enabled: settings.sms_sync_enabled,
        mms_sync_enabled: settings.mms_sync_enabled,
        media_wifi_only: settings.media_wifi_only,
        phone_read_enabled: settings.phone_read_enabled,
        notification_mark_read_enabled: settings.notification_mark_read_enabled,
    }
}
pub(super) fn gateway_settings(settings: NativeGatewaySettings) -> GatewaySettings {
    GatewaySettings {
        mirroring_enabled: settings.mirroring_enabled,
        mirroring_wifi_only: settings.mirroring_wifi_only,
        skip_silent: settings.skip_silent,
        sms_sync_enabled: settings.sms_sync_enabled,
        mms_sync_enabled: settings.mms_sync_enabled,
        media_wifi_only: settings.media_wifi_only,
        phone_read_enabled: settings.phone_read_enabled,
        notification_mark_read_enabled: settings.notification_mark_read_enabled,
    }
}
pub(super) fn gateway_platform(platform: NativeGatewayPlatform) -> GatewayPlatform {
    match platform {
        NativeGatewayPlatform::Android => GatewayPlatform::Android,
        NativeGatewayPlatform::Ios => GatewayPlatform::Ios,
    }
}
pub(super) fn gateway_facts(facts: NativeGatewayHostFacts) -> GatewayHostFacts {
    GatewayHostFacts {
        wifi_connected: facts.wifi_connected,
        notification_listener_available: facts.notification_listener_available,
        sms_available: facts.sms_available,
        notification_is_silent: facts.notification_is_silent,
        phone_read_available: facts.phone_read_available,
        notification_mark_read_available: facts.notification_mark_read_available,
    }
}
pub(super) fn provider_row_ref(row: NativeProviderRowRef) -> ProviderRowRef {
    ProviderRowRef {
        source_generation: row.source_generation,
        subscription_id: row.subscription_id,
        provider_message_id: row.provider_message_id,
        provider_thread_id: row.provider_thread_id,
        provider_date_ms: row.provider_date_ms,
        source_row_fingerprint: row.source_row_fingerprint,
    }
}
pub(super) fn phone_read_transport(value: NativePhoneReadTransport) -> PhoneReadTransport {
    match value {
        NativePhoneReadTransport::SMS => PhoneReadTransport::Sms,
        NativePhoneReadTransport::MMS => PhoneReadTransport::Mms,
    }
}
pub(super) fn phone_read_transport_view(value: PhoneReadTransport) -> NativePhoneReadTransport {
    match value {
        PhoneReadTransport::Sms => NativePhoneReadTransport::SMS,
        PhoneReadTransport::Mms => NativePhoneReadTransport::MMS,
    }
}
pub(super) fn phone_read_candidate(
    value: NativePhoneReadCandidate,
) -> Result<PhoneReadCandidate, MobileBindingsError> {
    Ok(PhoneReadCandidate {
        message_id: MessageId::from_str(&value.message_id)
            .map_err(|_| MobileBindingsError::InvalidRequest)?,
        transport: phone_read_transport(value.transport),
        local_order: value.local_order,
        row: provider_row_ref(value.row),
        transaction_id: value.transaction_id,
    })
}
pub(super) fn phone_read_candidate_view(value: PhoneReadCandidate) -> NativePhoneReadCandidate {
    NativePhoneReadCandidate {
        message_id: value.message_id.to_string(),
        transport: phone_read_transport_view(value.transport),
        local_order: value.local_order,
        row: provider_row_ref_view(value.row),
        transaction_id: value.transaction_id,
    }
}
pub(super) fn provider_row_ref_view(row: ProviderRowRef) -> NativeProviderRowRef {
    NativeProviderRowRef {
        source_generation: row.source_generation,
        subscription_id: row.subscription_id,
        provider_message_id: row.provider_message_id,
        provider_thread_id: row.provider_thread_id,
        provider_date_ms: row.provider_date_ms,
        source_row_fingerprint: row.source_row_fingerprint,
    }
}
pub(super) fn notification_target_view(value: NotificationTarget) -> NativeNotificationTarget {
    NativeNotificationTarget {
        source_device_id: value.source_device_id,
        notification_key: value.notification_key,
        lifetime: value.lifetime,
    }
}
pub(super) fn notification_snapshot_view(
    value: peppy_client_core::NotificationSnapshot,
) -> NativeNotificationSnapshot {
    NativeNotificationSnapshot {
        notifications: value
            .notifications
            .into_iter()
            .map(|n| NativeMirroredNotification {
                target: notification_target_view(n.target),
                package_name: n.package_name,
                app_name: n.app_name,
                title: n.title,
                text: n.text,
                category: n.category,
                posted_at: n.posted_at,
                dismissible: n.dismissible,
                seen: n.seen,
                dismissal_pending: n.dismissal_pending,
            })
            .collect(),
        app_filters: value
            .app_filters
            .into_iter()
            .map(|f| NativeAppFilter {
                source_device_id: f.source_device_id,
                package_name: f.package_name,
                app_name: f.app_name,
                muted: f.muted,
            })
            .collect(),
    }
}

pub(super) fn snapshot_progress_view(
    progress: peppy_client_core::SnapshotProgress,
) -> NativeSnapshotProgress {
    NativeSnapshotProgress {
        generation: progress.generation,
        high_water: progress.high_water.0.to_string(),
        expected_records: progress.expected_records,
        received_records: progress.received_records,
        last_cursor: progress.last_cursor.0.to_string(),
        server_compaction_generation: progress.server_compaction_generation.map(|v| v.to_string()),
        manifest: progress.manifest,
    }
}

pub(super) fn payload_view(payload: peppy_client_core::MessagePayload) -> NativeMessage {
    NativeMessage {
        message_id: payload.record.message_id.to_string(),
        conversation_id: payload.record.conversation_id.to_string(),
        sender_address: payload.sender_address,
        recipients: payload.recipients,
        body: payload.body,
        subject: payload.subject,
        transport: transport_name(payload.transport).into(),
        attachment_ids: payload
            .record
            .attachments
            .into_iter()
            .map(|a| a.attachment_id.to_string())
            .collect(),
        incoming: matches!(payload.direction, peppy_client_core::Direction::Incoming),
        seen: false,
        send_state: None,
        send_refusal: None,
        sent_at_ms: payload.sent_at_ms.filter(|time| *time > 0),
        rcs_status: None,
        rcs_reported: false,
    }
}

pub(super) fn transport_name(transport: Transport) -> &'static str {
    match transport {
        Transport::Sms => "sms",
        Transport::Mms => "mms",
        Transport::Rcs => "rcs",
    }
}

pub(super) fn attachment_state(state: AttachmentState) -> NativeAttachmentState {
    match state {
        AttachmentState::PendingUpload => NativeAttachmentState::PendingUpload,
        AttachmentState::Uploaded => NativeAttachmentState::Uploaded,
        AttachmentState::PendingDownload => NativeAttachmentState::PendingDownload,
        AttachmentState::Available => NativeAttachmentState::Available,
    }
}

pub(super) fn attachment_view(info: AttachmentInfo) -> NativeAttachmentInfo {
    NativeAttachmentInfo {
        attachment_id: info.attachment_id.to_string(),
        media_type: info.media_type,
        display_name: info.display_name,
        plaintext_bytes: info.plaintext_bytes,
        ciphertext_bytes: info.ciphertext_bytes,
        ciphertext_sha256: info.ciphertext_sha256,
        state: attachment_state(info.state),
    }
}

pub(super) fn cipher_view(object: CipherObject) -> NativeCipherObject {
    NativeCipherObject {
        attachment_id: object.attachment_id.to_string(),
        ciphertext_bytes: object.ciphertext_bytes,
        ciphertext_sha256: object.ciphertext_sha256,
        remote_object_id: object.remote_object_id,
    }
}

pub(super) fn attachment_use_kind(value: NativeAttachmentUseKind) -> AttachmentUseKind {
    match value {
        NativeAttachmentUseKind::MessageHistory => AttachmentUseKind::MessageHistory,
        NativeAttachmentUseKind::PendingSend => AttachmentUseKind::PendingSend,
        NativeAttachmentUseKind::ContactPhoto => AttachmentUseKind::ContactPhoto,
        NativeAttachmentUseKind::RestoreCritical => AttachmentUseKind::RestoreCritical,
    }
}

pub(super) fn attachment_use_kind_view(value: AttachmentUseKind) -> NativeAttachmentUseKind {
    match value {
        AttachmentUseKind::MessageHistory => NativeAttachmentUseKind::MessageHistory,
        AttachmentUseKind::PendingSend => NativeAttachmentUseKind::PendingSend,
        AttachmentUseKind::ContactPhoto => NativeAttachmentUseKind::ContactPhoto,
        AttachmentUseKind::RestoreCritical => NativeAttachmentUseKind::RestoreCritical,
    }
}

pub(super) fn retention_operation_view(
    value: peppy_client_core::PendingAttachmentUseOperation,
) -> NativePendingAttachmentRetentionOperation {
    NativePendingAttachmentRetentionOperation {
        operation: match value.operation {
            AttachmentUseOperationKind::Register => NativeAttachmentUseOperationKind::Register,
            AttachmentUseOperationKind::Release => NativeAttachmentUseOperationKind::Release,
        },
        use_id: value.use_id.to_string(),
        attachment_id: value.attachment_id.to_string(),
        device_id: value.device_id.to_string(),
        kind: attachment_use_kind_view(value.kind),
    }
}

pub(super) fn retention_state_view(
    value: AttachmentRetentionState,
) -> NativeAttachmentRetentionState {
    NativeAttachmentRetentionState {
        remote: match value.remote {
            peppy_client_core::RemoteAttachmentState::Available => {
                NativeRemoteAttachmentState::Available
            }
            peppy_client_core::RemoteAttachmentState::RemovedByStoragePolicy => {
                NativeRemoteAttachmentState::RemovedByStoragePolicy
            }
        },
        local_available: value.local_available,
    }
}

pub(super) fn gateway_mms_cleanup_view(value: GatewayMmsCleanup) -> NativeGatewayMmsCleanup {
    NativeGatewayMmsCleanup {
        marked: value.marked,
        unlinked: value.unlinked,
        pending_unlink: value.pending_unlink,
    }
}

pub(super) fn send_result(result: NativeSendResult) -> SendResult {
    match result {
        NativeSendResult::Submitted => SendResult::Submitted,
        NativeSendResult::Sent => SendResult::Sent,
        NativeSendResult::Delivered => SendResult::Delivered,
        NativeSendResult::FailedBeforeSubmission => SendResult::FailedBeforeSubmission,
        NativeSendResult::FailedConfirmed => SendResult::FailedConfirmed,
    }
}

pub(super) fn permit_view(decision: PermitDecision) -> NativePermit {
    match decision {
        PermitDecision::Permit(ReceivedCommand {
            command_id,
            subscription_id,
            message,
        }) => NativePermit {
            state: NativePermitState::Permit,
            command: Some(NativeCarrierCommand {
                command_id: command_id.to_string(),
                subscription_id,
                message: payload_view(message),
            }),
            existing_send_state: None,
        },
        PermitDecision::AlreadyAttempted(state) => NativePermit {
            state: NativePermitState::AlreadyAttempted,
            command: None,
            existing_send_state: Some(send_state_name(state).to_owned()),
        },
        PermitDecision::Blocked(block) => NativePermit {
            state: match block {
                PermitBlock::NotReceived => NativePermitState::NotReceived,
                PermitBlock::StaleEpoch => NativePermitState::StaleEpoch,
                PermitBlock::EpochNotActive => NativePermitState::EpochNotActive,
                PermitBlock::MediaUnavailable => NativePermitState::MediaUnavailable,
                PermitBlock::Historical => NativePermitState::Historical,
                PermitBlock::CancellationRequested => NativePermitState::CancellationRequested,
                PermitBlock::RuleHeld => NativePermitState::RuleHeld,
                PermitBlock::RestoreGuarded => NativePermitState::RestoreGuarded,
                PermitBlock::RouteUnavailable => NativePermitState::RouteUnavailable,
                PermitBlock::UnknownRoute => NativePermitState::UnknownRoute,
                PermitBlock::MappingUnproven => NativePermitState::MappingUnproven,
                PermitBlock::CarrierOnlyProofUnavailable => {
                    NativePermitState::CarrierOnlyProofUnavailable
                }
                PermitBlock::GroupRefused(reason) => rcs_native::group_refusal_state(reason),
                PermitBlock::GroupCreatePending => NativePermitState::GroupCreatePending,
            },
            command: None,
            existing_send_state: None,
        },
    }
}

pub(super) fn send_cancellation_view(view: SendCancellationView) -> NativeSendCancellationView {
    NativeSendCancellationView {
        state: match view.state {
            SendCancellationState::None => NativeSendCancellationState::None,
            SendCancellationState::Requested => NativeSendCancellationState::Requested,
            SendCancellationState::Confirmed => NativeSendCancellationState::Confirmed,
            SendCancellationState::TooLate => NativeSendCancellationState::TooLate,
            SendCancellationState::Unknown => NativeSendCancellationState::Unknown,
        },
        can_request: view.can_request,
        requires_gateway_update: view.requires_gateway_update,
    }
}
pub(super) fn draft_view(
    draft: peppy_client_core::ComposeDraft,
) -> Result<NativeComposeDraft, MobileBindingsError> {
    Ok(NativeComposeDraft {
        draft_id: draft.draft_id.to_string(),
        conversation_id: draft.conversation_id.to_string(),
        text: draft.text,
        recipients: draft.recipients,
        attachment_ids: draft
            .attachment_ids
            .into_iter()
            .map(|id| id.to_string())
            .collect(),
        route_json: draft
            .route
            .map(|route| serde_json::to_string(&route))
            .transpose()
            .map_err(|_| MobileBindingsError::Database)?,
        revision: draft.revision,
    })
}

pub(super) fn draft_update(
    update: NativeComposeDraftUpdate,
) -> Result<ComposeDraftUpdate, MobileBindingsError> {
    Ok(ComposeDraftUpdate {
        group_name: None,
        text: update.text,
        recipients: update.recipients,
        attachment_ids: update
            .attachment_ids
            .into_iter()
            .map(|id| parse_id(&id))
            .collect::<Result<_, _>>()?,
        route: update
            .route_json
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|_| MobileBindingsError::InvalidRequest)?,
    })
}

pub(super) fn mms_input(input: NativeMmsAcquisitionInput) -> MmsAcquisitionInput {
    MmsAcquisitionInput {
        source: MmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
        },
        direction: if input.incoming {
            peppy_client_core::Direction::Incoming
        } else {
            peppy_client_core::Direction::Outgoing
        },
        sender_address: input.sender_address,
        recipients: input.recipients,
        subject: input.subject,
        body: input.body,
        imported: input.imported,
        observed_at_ms: input.observed_at_ms,
        provider_read: input.provider_read,
        transaction_id: input.transaction_id,
    }
}
pub(super) fn incoming_sms(sms: NativeIncomingSms) -> Result<IncomingSms, MobileBindingsError> {
    Ok(IncomingSms {
        conversation_id: sms.conversation_id.as_deref().map(parse_id).transpose()?,
        sender_address: sms.sender_address,
        body: sms.body,
        provider_message_id: sms.provider_message_id,
        imported: sms.imported,
    })
}
pub(super) fn sms_input(input: NativeSmsProviderAcquisitionInput) -> SmsAcquisitionInput {
    SmsAcquisitionInput {
        source: SmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
            broadcast_id: input.source.broadcast_id,
        },
        direction: if input.incoming {
            peppy_client_core::Direction::Incoming
        } else {
            peppy_client_core::Direction::Outgoing
        },
        sender_address: input.sender_address,
        recipients: input.recipients,
        body: input.body,
        imported: input.imported,
        sent_at_ms: input.sent_at_ms,
        date_sent_ms: input.date_sent_ms,
        creator: input.creator,
        provider_read: input.provider_read,
        source_row_fingerprint: input.source_row_fingerprint,
    }
}
pub(super) fn sms_input_view(input: SmsAcquisitionInput) -> NativeSmsProviderAcquisitionInput {
    NativeSmsProviderAcquisitionInput {
        source: NativeSmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
            broadcast_id: input.source.broadcast_id,
        },
        incoming: input.direction == peppy_client_core::Direction::Incoming,
        sender_address: input.sender_address,
        recipients: input.recipients,
        body: input.body,
        imported: input.imported,
        sent_at_ms: input.sent_at_ms,
        date_sent_ms: input.date_sent_ms,
        creator: input.creator,
        provider_read: input.provider_read,
        source_row_fingerprint: input.source_row_fingerprint,
    }
}
pub(super) fn sms_state_view(state: SmsAcquisitionState) -> NativeSmsAcquisitionState {
    match state {
        SmsAcquisitionState::Pending => NativeSmsAcquisitionState::Pending,
        SmsAcquisitionState::Unavailable => NativeSmsAcquisitionState::Unavailable,
        SmsAcquisitionState::Complete => NativeSmsAcquisitionState::Complete,
        SmsAcquisitionState::Paused => NativeSmsAcquisitionState::Paused,
    }
}
pub(super) fn sms_state(state: NativeSmsAcquisitionState) -> SmsAcquisitionState {
    match state {
        NativeSmsAcquisitionState::Pending => SmsAcquisitionState::Pending,
        NativeSmsAcquisitionState::Unavailable => SmsAcquisitionState::Unavailable,
        NativeSmsAcquisitionState::Complete => SmsAcquisitionState::Complete,
        NativeSmsAcquisitionState::Paused => SmsAcquisitionState::Paused,
    }
}
pub(super) fn sms_acquisition_view(
    item: peppy_client_core::SmsAcquisition,
) -> NativeSmsAcquisition {
    NativeSmsAcquisition {
        acquisition_id: item.acquisition_id,
        conversation_id: item.conversation_id.to_string(),
        input: sms_input_view(item.input),
        state: sms_state_view(item.state),
        reason: item.reason,
    }
}
pub(super) fn sms_scan_plan_view(plan: SmsScanPlan) -> NativeSmsScanPlan {
    NativeSmsScanPlan {
        source_generation: plan.source_generation,
        subscription_id: plan.subscription_id,
        imported: plan.imported,
        checkpoint: plan.checkpoint,
        descending: plan.descending,
        history_floor: plan.history_floor,
        history_upper_bound: plan.history_upper_bound,
        history_complete: plan.history_complete,
        paused: plan.paused,
        pending_recheck_cursor: plan.pending_recheck_cursor,
        live_gap: plan.live_gap.map(|gap| NativeSmsLiveGapPlan {
            source_generation: gap.source_generation,
            subscription_id: gap.subscription_id,
            upper_bound: gap.upper_bound,
            floor: gap.floor,
            cursor: gap.cursor,
            token: gap.token,
        }),
        budget: plan.budget,
    }
}
pub(super) fn sms_reconciliation_plan_view(
    plan: SmsReconciliationPlan,
) -> NativeSmsReconciliationPlan {
    NativeSmsReconciliationPlan {
        source_generation: plan.source_generation,
        subscription_id: plan.subscription_id,
        cursor: plan.cursor,
        upper_bound: plan.upper_bound,
        floor: plan.floor,
        history_upper_bound: plan.history_upper_bound,
    }
}
pub(super) fn sms_history_status_view(status: SmsHistoryStatus) -> NativeSmsHistoryStatus {
    NativeSmsHistoryStatus {
        baseline_initialized: status.baseline_initialized,
        scanning: status.scanning,
        history_complete: status.history_complete,
        paused: status.paused,
        provider_error: status.provider_error,
        pending_count: status.pending_count,
        ambiguous_count: status.ambiguous_count,
    }
}
pub(super) fn mms_input_view(input: MmsAcquisitionInput) -> NativeMmsAcquisitionInput {
    NativeMmsAcquisitionInput {
        source: NativeMmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
        },
        incoming: input.direction == peppy_client_core::Direction::Incoming,
        sender_address: input.sender_address,
        recipients: input.recipients,
        subject: input.subject,
        body: input.body,
        imported: input.imported,
        observed_at_ms: input.observed_at_ms,
        provider_read: input.provider_read,
        transaction_id: input.transaction_id,
    }
}
pub(super) fn mms_state(state: NativeMmsAcquisitionState) -> MmsAcquisitionState {
    match state {
        NativeMmsAcquisitionState::Pending => MmsAcquisitionState::Pending,
        NativeMmsAcquisitionState::Blocked => MmsAcquisitionState::Blocked,
        NativeMmsAcquisitionState::Unavailable => MmsAcquisitionState::Unavailable,
        NativeMmsAcquisitionState::Complete => MmsAcquisitionState::Complete,
    }
}
pub(super) fn mms_state_view(state: MmsAcquisitionState) -> NativeMmsAcquisitionState {
    match state {
        MmsAcquisitionState::Pending => NativeMmsAcquisitionState::Pending,
        MmsAcquisitionState::Blocked => NativeMmsAcquisitionState::Blocked,
        MmsAcquisitionState::Unavailable => NativeMmsAcquisitionState::Unavailable,
        MmsAcquisitionState::Complete => NativeMmsAcquisitionState::Complete,
    }
}
pub(super) fn mms_backfill_pause_view(value: MmsBackfillPause) -> NativeMmsBackfillPause {
    match value {
        MmsBackfillPause::AbsoluteRecoveryCapacity => {
            NativeMmsBackfillPause::AbsoluteRecoveryCapacity
        }
        MmsBackfillPause::RecoveryCapacity => NativeMmsBackfillPause::RecoveryCapacity,
        MmsBackfillPause::LocalCapacity => NativeMmsBackfillPause::LocalCapacity,
        MmsBackfillPause::RemoteStorage => NativeMmsBackfillPause::RemoteStorage,
    }
}
pub(super) fn mms_backfill_phase(value: NativeMmsBackfillPhase) -> MmsBackfillPhase {
    match value {
        NativeMmsBackfillPhase::Live => MmsBackfillPhase::Live,
        NativeMmsBackfillPhase::LiveGap => MmsBackfillPhase::LiveGap,
        NativeMmsBackfillPhase::ProviderRescan => MmsBackfillPhase::ProviderRescan,
        NativeMmsBackfillPhase::History => MmsBackfillPhase::History,
        NativeMmsBackfillPhase::Recheck => MmsBackfillPhase::Recheck,
    }
}
pub(super) fn mms_backfill_phase_view(value: MmsBackfillPhase) -> NativeMmsBackfillPhase {
    match value {
        MmsBackfillPhase::Live => NativeMmsBackfillPhase::Live,
        MmsBackfillPhase::LiveGap => NativeMmsBackfillPhase::LiveGap,
        MmsBackfillPhase::ProviderRescan => NativeMmsBackfillPhase::ProviderRescan,
        MmsBackfillPhase::History => NativeMmsBackfillPhase::History,
        MmsBackfillPhase::Recheck => NativeMmsBackfillPhase::Recheck,
    }
}
pub(super) fn mms_backfill_direction_view(
    value: peppy_client_core::Direction,
) -> NativeMmsBackfillDirection {
    match value {
        peppy_client_core::Direction::Incoming => NativeMmsBackfillDirection::Incoming,
        peppy_client_core::Direction::Outgoing => NativeMmsBackfillDirection::Outgoing,
    }
}
pub(super) fn mms_backfill_recheck_conditions(
    value: NativeMmsBackfillRecheckConditions,
) -> MmsBackfillRecheckConditions {
    MmsBackfillRecheckConditions {
        charging: value.charging,
        capacity_changed: value.capacity_changed,
        explicit_refresh: value.explicit_refresh,
        provider_changed: value.provider_changed,
    }
}
pub(super) fn mms_backfill_recheck_outcome(
    value: NativeMmsBackfillRecheckOutcome,
) -> MmsBackfillRecheckOutcome {
    match value {
        NativeMmsBackfillRecheckOutcome::Verified => MmsBackfillRecheckOutcome::Verified,
        NativeMmsBackfillRecheckOutcome::Progress => MmsBackfillRecheckOutcome::Progress,
        NativeMmsBackfillRecheckOutcome::UnchangedUnavailable => {
            MmsBackfillRecheckOutcome::UnchangedUnavailable
        }
        NativeMmsBackfillRecheckOutcome::UnchangedPartUnavailable => {
            MmsBackfillRecheckOutcome::UnchangedPartUnavailable
        }
        NativeMmsBackfillRecheckOutcome::TransientFailure => {
            MmsBackfillRecheckOutcome::TransientFailure
        }
        NativeMmsBackfillRecheckOutcome::ProviderChanged => {
            MmsBackfillRecheckOutcome::ProviderChanged
        }
        NativeMmsBackfillRecheckOutcome::AwaitingProvider => {
            MmsBackfillRecheckOutcome::AwaitingProvider
        }
    }
}
pub(super) fn mms_backfill_status_view(
    value: peppy_client_core::MmsBackfillStatus,
) -> NativeMmsBackfillStatus {
    NativeMmsBackfillStatus {
        baseline_initialized: value.baseline_initialized,
        history_upper_bound: value.history_upper_bound,
        history_complete: value.history_complete,
        pause: value.pause.map(mms_backfill_pause_view),
        pending_count: value.pending_count,
        quarantined_count: value.quarantined_count,
        recheck_cursor: value.recheck_cursor,
    }
}
pub(super) fn mms_backfill_scan_plan_view(value: MmsBackfillScanPlan) -> NativeMmsBackfillScanPlan {
    NativeMmsBackfillScanPlan {
        phase: mms_backfill_phase_view(value.phase),
        source_generation: value.source_generation,
        subscription_id: value.subscription_id,
        cursor: value.cursor,
        provider_rescan_token: value.provider_rescan_token,
        live_gap_token: value.live_gap_token,
        descending: value.descending,
        history_floor: value.history_floor,
        history_upper_bound: value.history_upper_bound,
        history_complete: value.history_complete,
        paused: value.paused,
        pause: value.pause.map(mms_backfill_pause_view),
        budget: value.budget as u64,
    }
}
pub(super) fn mms_preview_state(value: NativeMmsPreviewState) -> MmsPreviewState {
    match value {
        NativeMmsPreviewState::Pending => MmsPreviewState::Pending,
        NativeMmsPreviewState::Deferred => MmsPreviewState::Deferred,
        NativeMmsPreviewState::PermanentlyUnavailable => MmsPreviewState::PermanentlyUnavailable,
        NativeMmsPreviewState::Ready => MmsPreviewState::Ready,
    }
}
pub(super) fn mms_preview_state_view(value: MmsPreviewState) -> NativeMmsPreviewState {
    match value {
        MmsPreviewState::Pending => NativeMmsPreviewState::Pending,
        MmsPreviewState::Deferred => NativeMmsPreviewState::Deferred,
        MmsPreviewState::PermanentlyUnavailable => NativeMmsPreviewState::PermanentlyUnavailable,
        MmsPreviewState::Ready => NativeMmsPreviewState::Ready,
    }
}
pub(super) fn mms_quarantine_view(
    value: MmsProviderIdentityQuarantine,
) -> NativeMmsProviderIdentityQuarantine {
    NativeMmsProviderIdentityQuarantine {
        source: NativeMmsSource {
            source_generation: value.source.source_generation,
            subscription_id: value.source.subscription_id,
            provider_message_id: value.source.provider_message_id,
            provider_thread_id: value.source.provider_thread_id,
        },
        incoming: value.direction == peppy_client_core::Direction::Incoming,
        reason: value.reason,
    }
}
pub(super) fn mms_begin_outcome_view(value: MmsBeginOutcome) -> NativeMmsBeginOutcome {
    match value {
        MmsBeginOutcome::Acquired(acquisition) => NativeMmsBeginOutcome::Acquired {
            acquisition: Box::new(mms_acquisition_view(acquisition)),
        },
        MmsBeginOutcome::Quarantined(quarantine) => NativeMmsBeginOutcome::Quarantined {
            quarantine: mms_quarantine_view(quarantine),
        },
    }
}
pub(super) fn mms_backfill_recheck_request_view(
    value: MmsBackfillRecheckRequest,
) -> NativeMmsBackfillRecheckRequest {
    NativeMmsBackfillRecheckRequest {
        acquisition_id: value.acquisition_id,
        provider_message_id: value.provider_message_id,
        direction: mms_backfill_direction_view(value.direction),
        state: mms_state_view(value.state),
    }
}
pub(super) fn mms_backfill_recheck_view(value: MmsBackfillRecheck) -> NativeMmsBackfillRecheck {
    NativeMmsBackfillRecheck {
        requests: value
            .requests
            .into_iter()
            .map(mms_backfill_recheck_request_view)
            .collect(),
        cursor: value.cursor,
        budget: value.budget as u64,
        continuation_due: value.continuation_due,
    }
}
pub(super) fn mms_acquisition_view(
    item: peppy_client_core::MmsAcquisition,
) -> NativeMmsAcquisition {
    NativeMmsAcquisition {
        acquisition_id: item.acquisition_id,
        conversation_id: item.conversation_id.to_string(),
        input: mms_input_view(item.input),
        state: mms_state_view(item.state),
        reason: item.reason,
        attachment_ids: item
            .attachment_ids
            .into_iter()
            .map(|id| id.to_string())
            .collect(),
    }
}
