use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_client_core::{
    Cursor, DraftPushOutcome, DraftReviewCandidate, DraftTerminalReasonCore, EnvelopeId,
    GatewayRoute, IngestResult, MAX_REPLAY_PAGE, RawReplayRecord, RawSnapshotRecord,
    RemoteDraftChange, SnapshotProgress, SnapshotPurpose,
};
use peppy_hosted_api::drafts::{
    DraftChange, DraftChangesResponse, DraftTerminalReason, PutDraftRevisionRequest,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_BATCH: usize = 1_000;
const MAX_SNAPSHOT_PAGE: usize = 500;

fn draft_send_failure(error: CoreError, expected_revision: u64) -> Failure {
    let mut failure = core(error);
    if failure.code == "draft-not-synced" {
        failure.current_revision = Some(expected_revision.to_string());
    }
    failure
}

fn draft_id(args: &Value) -> Result<DraftId, Failure> {
    required_string(args, "draftId")?
        .parse()
        .map_err(|_| invalid())
}

fn require_empty(args: Value) -> Result<(), Failure> {
    if args.as_object().is_some_and(|value| value.is_empty()) {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn draft_timestamp_ms(value: &str) -> Result<i64, Failure> {
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|_| invalid())
        .and_then(|value| {
            i64::try_from(value.unix_timestamp_nanos().div_euclid(1_000_000)).map_err(|_| invalid())
        })
}

fn remote_draft_change(change: DraftChange) -> Result<RemoteDraftChange, Failure> {
    Ok(match change {
        DraftChange::Head {
            draft_id,
            branch_id,
            revision_id,
            parent_revision_id,
            sealed_record,
            attachment_ids,
            expires_at,
            ..
        } => RemoteDraftChange::Head {
            draft_id: DraftId(draft_id),
            branch_id,
            revision_id,
            parent_revision_id,
            sealed_record: URL_SAFE_NO_PAD
                .decode(sealed_record)
                .map_err(|_| invalid())?,
            attachment_ids: attachment_ids
                .into_iter()
                .map(peppy_client_core::AttachmentId)
                .collect(),
            expires_at_ms: draft_timestamp_ms(&expires_at)?,
        },
        DraftChange::BranchClosed {
            draft_id,
            branch_id,
            ..
        } => RemoteDraftChange::BranchClosed {
            draft_id: DraftId(draft_id),
            branch_id,
        },
        DraftChange::Terminal {
            draft_id,
            reason,
            command_id,
            ..
        } => RemoteDraftChange::Terminal {
            draft_id: DraftId(draft_id),
            reason: match reason {
                DraftTerminalReason::Sent => DraftTerminalReasonCore::Sent,
                DraftTerminalReason::Discarded => DraftTerminalReasonCore::Discarded,
                DraftTerminalReason::Expired => DraftTerminalReasonCore::Expired,
            },
            command_id: command_id.map(peppy_client_core::CommandId),
        },
    })
}

fn draft_push_outcome(args: &Value) -> Result<DraftPushOutcome, Failure> {
    let outcome = args
        .get("outcome")
        .and_then(Value::as_object)
        .ok_or_else(invalid)?;
    match outcome.get("kind").and_then(Value::as_str) {
        Some("accepted") => Ok(DraftPushOutcome::Accepted {
            branch_id: required_string(&Value::Object(outcome.clone()), "branchId")?
                .parse()
                .map_err(|_| invalid())?,
            expires_at_ms: outcome
                .get("expiresAtMs")
                .and_then(Value::as_i64)
                .ok_or_else(invalid)?,
            conflict: outcome
                .get("conflict")
                .and_then(Value::as_bool)
                .ok_or_else(invalid)?,
        }),
        Some("terminated") => Ok(DraftPushOutcome::Terminated(
            match outcome.get("reason").and_then(Value::as_str) {
                Some("sent") => DraftTerminalReasonCore::Sent,
                Some("discarded") => DraftTerminalReasonCore::Discarded,
                Some("expired") => DraftTerminalReasonCore::Expired,
                _ => return Err(invalid()),
            },
        )),
        Some("branch-limit") => Ok(DraftPushOutcome::BranchLimit),
        Some("attachment-unavailable") => Ok(DraftPushOutcome::AttachmentUnavailable),
        Some("rejected") => Ok(DraftPushOutcome::Rejected),
        _ => Err(invalid()),
    }
}

pub(super) fn handles(command: &str) -> bool {
    matches!(
        command,
        "receive_cursor"
            | "apply_pending"
            | "pending_outbox"
            | "ack_outbox"
            | "ingest"
            | "ingest_batch"
            | "_worker_observe_replay_head"
            | "sync_progress"
            | "key_status"
            | "activate_epoch"
            | "seal_pending"
            | "set_server_compaction_support"
            | "compaction_status"
            | "sync_work_status"
            | "compaction_backfill_step"
            | "begin_snapshot"
            | "begin_snapshot_manifest"
            | "snapshot_progress"
            | "append_snapshot_page"
            | "append_snapshot_manifest"
            | "finish_snapshot"
            | "_worker_local_attachment_ids"
    )
}

impl BrowserCore {
    pub(super) fn draft_sync_command(&self, command: &str, args: Value) -> Result<Value, Failure> {
        match command {
            "resolve_draft_conflict" => {
                let draft_id = draft_id(&args)?;
                let keep_branch = args
                    .get("keepBranchId")
                    .map(|value| {
                        if value.is_null() {
                            Ok(None)
                        } else {
                            value
                                .as_str()
                                .ok_or_else(invalid)?
                                .parse()
                                .map(Some)
                                .map_err(|_| invalid())
                        }
                    })
                    .transpose()?
                    .flatten();
                let client = self.client()?;
                let draft = client
                    .resolve_draft_conflict(draft_id, keep_branch)
                    .map_err(core)?;
                serde_json::to_value(
                    super::BrowserCore::draft_view_with_browser_attachments(client, &draft)
                        .map_err(core)?,
                )
                .map_err(|_| core(peppy_client_core::Error::Database))
            }
            "acknowledge_draft_notice" => {
                let draft_id = draft_id(&args)?;
                self.client()?
                    .acknowledge_draft_notice(draft_id)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_sync_supported" => {
                let supported = args
                    .get("supported")
                    .and_then(Value::as_bool)
                    .ok_or_else(invalid)?;
                self.client()?
                    .set_draft_sync_supported(supported)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_sync_cursor" => {
                require_empty(args)?;
                Ok(json!({"cursor": self.client()?.draft_sync_cursor().map_err(core)?}))
            }
            "_worker_draft_review_scan_candidates" => {
                require_empty(args)?;
                let candidates = self
                    .client()?
                    .draft_review_scan_candidates()
                    .map_err(core)?;
                Ok(
                    json!({"candidates": candidates.into_iter().map(|candidate| json!({
                    "draftId": candidate.draft_id.to_string(),
                    "branchId": candidate.branch_id.to_string(),
                    "revisionId": candidate.revision_id.to_string(),
                    "scanFence": candidate.scan_fence,
                })).collect::<Vec<_>>() }),
                )
            }
            "_worker_draft_finish_review_scan" => {
                let candidates = args
                    .get("candidates")
                    .and_then(Value::as_array)
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|entry| {
                        let scan_fence = required_string(entry, "scanFence")?;
                        hex_digest(scan_fence)?;
                        Ok(DraftReviewCandidate {
                            draft_id: draft_id(entry)?,
                            branch_id: required_string(entry, "branchId")?
                                .parse()
                                .map_err(|_| invalid())?,
                            revision_id: required_string(entry, "revisionId")?
                                .parse()
                                .map_err(|_| invalid())?,
                            scan_fence: scan_fence.to_owned(),
                        })
                    })
                    .collect::<Result<Vec<_>, Failure>>()?;
                let mut seen = std::collections::HashSet::new();
                if candidates
                    .iter()
                    .any(|candidate| !seen.insert(candidate.draft_id))
                {
                    return Err(invalid());
                }
                let mut branches = std::collections::HashSet::new();
                let heads = args
                    .get("heads")
                    .and_then(Value::as_array)
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|value| {
                        let change: DraftChange =
                            serde_json::from_value(value.clone()).map_err(|_| invalid())?;
                        let seq = change_seq(&change);
                        let parsed: i64 = seq.parse().map_err(|_| invalid())?;
                        if parsed <= 0 || parsed.to_string() != seq {
                            return Err(invalid());
                        }
                        match &change {
                            DraftChange::Head {
                                draft_id,
                                branch_id,
                                ..
                            } if seen.contains(&DraftId(*draft_id))
                                && branches.insert((*draft_id, *branch_id)) => {}
                            _ => return Err(invalid()),
                        }
                        remote_draft_change(change)
                    })
                    .collect::<Result<Vec<_>, Failure>>()?;
                self.client()?
                    .finish_draft_review_scan(&candidates, heads)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_bootstrap_required" => {
                require_empty(args)?;
                Ok(json!({"required": self.client()?.draft_bootstrap_required().map_err(core)?}))
            }
            "_worker_draft_attachment_ids" => {
                let object = args.as_object().ok_or_else(invalid)?;
                let client = self.client()?;
                let drafts = if object.is_empty() {
                    client.compose_drafts().map_err(core)?
                } else if object.len() == 1 {
                    let conversation: ConversationId = required_string(&args, "conversationId")?
                        .parse()
                        .map_err(|_| invalid())?;
                    let mut drafts = Vec::new();
                    if let Some((draft, _)) = client
                        .compose_draft_for_conversation(conversation)
                        .map_err(core)?
                    {
                        drafts.push(draft);
                    }
                    if let Some(survivor) =
                        client.conversation_redirect(conversation).map_err(core)?
                        && let Some((draft, _)) = client
                            .compose_draft_for_conversation(survivor)
                            .map_err(core)?
                    {
                        drafts.push(draft);
                    }
                    drafts
                } else {
                    return Err(invalid());
                };
                let mut ids = Vec::new();
                for draft in drafts {
                    ids.extend(
                        client
                            .draft_attachment_states(draft.draft_id)
                            .map_err(core)?
                            .into_iter()
                            .map(|(id, _)| id.to_string()),
                    );
                }
                Ok(json!({"attachmentIds": ids}))
            }
            "_worker_draft_apply_changes" => {
                let response: DraftChangesResponse =
                    serde_json::from_value(args).map_err(|_| invalid())?;
                canonical_cursor(&response.next_after)?;
                for change in &response.changes {
                    canonical_cursor(change_seq(change))?;
                }
                let changes = response
                    .changes
                    .into_iter()
                    .map(remote_draft_change)
                    .collect::<Result<Vec<_>, _>>()?;
                self.client()?
                    .apply_draft_changes(changes, &response.next_after)
                    .map_err(core)?;
                Ok(json!({"more": response.more, "nextAfter": response.next_after}))
            }
            "_worker_draft_finish_bootstrap" => {
                let ids = args
                    .get("draftIds")
                    .and_then(Value::as_array)
                    .ok_or_else(invalid)?;
                let ids = ids
                    .iter()
                    .map(|value| {
                        value
                            .as_str()
                            .ok_or_else(invalid)?
                            .parse()
                            .map_err(|_| invalid())
                    })
                    .collect::<Result<Vec<DraftId>, Failure>>()?;
                self.client()?.finish_draft_bootstrap(&ids).map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_pending_uploads" => {
                require_empty(args)?;
                let uploads = self.client()?.pending_draft_uploads().map_err(core)?;
                Ok(json!({"uploads": uploads.into_iter().map(|upload| json!({
                    "draftId": upload.draft_id.to_string(), "attachmentId": upload.object.attachment_id.to_string(),
                    "ciphertextBytes": upload.object.ciphertext_bytes, "ciphertextSha256": upload.object.ciphertext_sha256,
                    "remoteObjectId": upload.object.remote_object_id,
                })).collect::<Vec<_>>() }))
            }
            "_worker_draft_pending_pushes" => {
                require_empty(args)?;
                let pushes = self.client()?.pending_draft_pushes().map_err(core)?;
                Ok(json!({"pushes": pushes.into_iter().map(|push| {
                    let request = PutDraftRevisionRequest { base_revision_id: push.base_revision_id, sealed_record: URL_SAFE_NO_PAD.encode(push.sealed_record), attachment_ids: push.attachment_ids.into_iter().map(|id| id.0).collect(), authored: push.authored, resolves_branch_ids: push.resolves_branch_ids };
                    json!({"draftId": push.draft_id.to_string(), "revisionId": push.revision_id.to_string(), "request": request})
                }).collect::<Vec<_>>() }))
            }
            "_worker_draft_mark_push_attempt" => {
                let revision_id = required_string(&args, "revisionId")?
                    .parse()
                    .map_err(|_| invalid())?;
                let attempted = self
                    .client()?
                    .mark_draft_push_attempt(draft_id(&args)?, revision_id)
                    .map_err(core)?;
                Ok(json!({"attempted": attempted}))
            }
            "_worker_draft_record_push" => {
                let revision_id: uuid::Uuid = required_string(&args, "revisionId")?
                    .parse()
                    .map_err(|_| invalid())?;
                let outcome = draft_push_outcome(&args)?;
                let accepted = args.get("outcome").ok_or_else(invalid)?;
                let has_receipt_revision = if let Some(value) = accepted.get("revisionId") {
                    let receipt_revision: uuid::Uuid = value
                        .as_str()
                        .ok_or_else(invalid)?
                        .parse()
                        .map_err(|_| invalid())?;
                    if receipt_revision != revision_id {
                        return Err(invalid());
                    }
                    true
                } else {
                    false
                };
                let base_revision_id = match args.get("baseRevisionId") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(value)) => Some(value.parse().map_err(|_| invalid())?),
                    Some(_) => return Err(invalid()),
                };
                let duplicate = match accepted.get("duplicate") {
                    None => true,
                    Some(value) => value.as_bool().ok_or_else(invalid)?,
                };
                let client = self.client()?;
                if has_receipt_revision {
                    client.record_draft_push_receipt(
                        draft_id(&args)?,
                        revision_id,
                        outcome,
                        base_revision_id,
                        duplicate,
                    )
                } else {
                    client.record_draft_push(draft_id(&args)?, revision_id, outcome)
                }
                .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_pending_discards" => {
                require_empty(args)?;
                let ids = self.client()?.pending_draft_discards().map_err(core)?;
                Ok(
                    json!({"draftIds": ids.into_iter().map(|id| id.to_string()).collect::<Vec<_>>() }),
                )
            }
            "_worker_draft_record_discard" => {
                self.client()?
                    .record_draft_discard(draft_id(&args)?)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_attachment_transfer_failure" => {
                let attachment_id = required_string(&args, "attachmentId")?
                    .parse()
                    .map_err(|_| invalid())?;
                let direction = match required_string(&args, "direction")? {
                    "upload" => peppy_client_core::DraftTransferDirection::Upload,
                    "download" => peppy_client_core::DraftTransferDirection::Download,
                    _ => return Err(invalid()),
                };
                self.client()?
                    .record_draft_attachment_transfer_failure(attachment_id, direction)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_attachment_transfer_clear" => {
                let attachment_id = required_string(&args, "attachmentId")?
                    .parse()
                    .map_err(|_| invalid())?;
                self.client()?
                    .clear_draft_attachment_transfer_failure(attachment_id)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_begin_send" => {
                let expected_revision: u64 = required_string(&args, "expectedRevision")?
                    .parse()
                    .map_err(|_| invalid())?;
                let draft_id = draft_id(&args)?;
                let client = self.client()?;
                let draft = client
                    .compose_draft(draft_id)
                    .map_err(core)?
                    .ok_or_else(invalid)?;
                let Some(route) = draft.route.as_ref() else {
                    return Err(invalid());
                };
                let input = DraftInput {
                    id: draft.draft_id.to_string(),
                    conversation_id: draft.conversation_id.to_string(),
                    text: draft.text.clone(),
                    recipient_ids: draft.recipients.clone(),
                    attachment_ids: draft
                        .attachment_ids
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                    gateway_id: Some(match route {
                        GatewayRoute::Carrier {
                            gateway_device_id, ..
                        }
                        | GatewayRoute::RcsLink { gateway_device_id } => {
                            gateway_device_id.to_string()
                        }
                    }),
                    sim_id: match route {
                        GatewayRoute::Carrier {
                            subscription_id, ..
                        } => Some(subscription_id.clone()),
                        GatewayRoute::RcsLink { .. } => None,
                    },
                    expected_revision: expected_revision.to_string(),
                    group_name: draft.group_name.clone(),
                    expected_member_revision: args
                        .get("expectedMemberRevision")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    group_create_confirm_duplicate: args
                        .get("groupCreateConfirmDuplicate")
                        .and_then(Value::as_bool),
                    reply_to: match args.get("replyTo") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(value)) => Some(value.clone()),
                        Some(_) => return Err(invalid()),
                    },
                };
                let gateways = self
                    .gateways_known
                    .then(|| self.context.gateways.as_deref().unwrap_or(&[]));
                let parts = compose::prepared_draft_send_parts(client, &input, gateways)
                    .map_err(compose_failure)?;
                let group = compose::prepared_draft_send_group(&input).map_err(compose_failure)?;
                let reply_to = compose::draft_reply_target(&input).map_err(compose_failure)?;
                let gate = match client.begin_draft_send_for_group_with_reply(
                    draft_id,
                    expected_revision,
                    parts,
                    group,
                    reply_to,
                ) {
                    Ok(gate) => gate,
                    Err(error) => {
                        if compose::is_reply_target_refusal(&error) {
                            return Err(compose_failure(compose::reply_target_unavailable()));
                        } else if error == CoreError::DraftNotSynced
                            && client.draft_send_review_required(draft_id).map_err(core)?
                        {
                            return Err(Failure::new(
                                "draft-review-required",
                                "Review the conflicting draft before sending.",
                            ));
                        }
                        return Err(draft_send_failure(error, expected_revision));
                    }
                };
                if gate
                    .remote
                    .as_ref()
                    .is_some_and(|remote| remote.expected_revision != expected_revision)
                {
                    return Err(Failure::new(
                        "draft-earlier-send-unconfirmed",
                        "The earlier send has not been confirmed.",
                    ));
                }
                Ok(
                    json!({"remote": gate.remote.map(|value| json!({"draftId": value.draft_id.to_string(), "revisionId": value.revision_id.to_string(), "commandId": value.command_id.to_string()}))}),
                )
            }
            "_worker_draft_prepare_send" => {
                let input: DraftInput =
                    serde_json::from_value(args.get("input").cloned().ok_or_else(invalid)?)
                        .map_err(|_| invalid())?;
                let client = self.client()?;
                let gateways = self
                    .gateways_known
                    .then(|| self.context.gateways.as_deref().unwrap_or(&[]));
                let prepared = compose::prepare_draft_send(client, &input, gateways)
                    .map_err(compose_failure)?;
                match prepared {
                    compose::PreparedDraftSend::Ready(input) => serde_json::to_value(input),
                    compose::PreparedDraftSend::Refused(view) => serde_json::to_value(view),
                }
                .map_err(|_| core(peppy_client_core::Error::Database))
            }
            "_worker_draft_abort_send_intent" => {
                let command_id = required_string(&args, "commandId")?
                    .parse()
                    .map_err(|_| invalid())?;
                self.client()?
                    .abort_draft_send_intent(draft_id(&args)?, command_id)
                    .map_err(core)?;
                Ok(json!({}))
            }
            "_worker_draft_send_accepted" => {
                let input: DraftInput =
                    serde_json::from_value(args.get("input").cloned().ok_or_else(invalid)?)
                        .map_err(|_| invalid())?;
                let command_id = required_string(&args, "commandId")?
                    .parse()
                    .map_err(|_| invalid())?;
                let client = self.client()?;
                serde_json::to_value(
                    compose::send_draft_accepted(client, &input, command_id)
                        .map_err(compose_failure)?,
                )
                .map_err(|_| core(peppy_client_core::Error::Database))
            }
            _ => Err(unknown_command()),
        }
    }

    pub(super) fn sync_command(&self, command: &str, args: Value) -> Result<Value, Failure> {
        match command {
            "receive_cursor" => self.receive_cursor(),
            "apply_pending" => self.apply_pending(args),
            "pending_outbox" => self.pending_outbox(args),
            "ack_outbox" => self.ack_outbox(args),
            "ingest" => self.ingest(args),
            "ingest_batch" => self.ingest_batch(args),
            "_worker_observe_replay_head" => {
                let cursor = parse_cursor(required_string(&args, "highWaterCursor")?)?;
                self.client()?.observe_replay_head(cursor).map_err(core)?;
                Ok(json!({}))
            }
            "sync_progress" => self.sync_progress(),
            "key_status" => self.key_status(),
            "activate_epoch" => self.activate_epoch(args),
            "seal_pending" => self.seal_pending(args),
            "set_server_compaction_support" => self.set_server_compaction_support(args),
            "compaction_status" => self.compaction_status(),
            "sync_work_status" => self.sync_work_status(),
            "compaction_backfill_step" => self.compaction_backfill_step(args),
            "begin_snapshot" => self.begin_snapshot(args),
            "begin_snapshot_manifest" => self.begin_snapshot_manifest(args),
            "snapshot_progress" => self.snapshot_progress(),
            "append_snapshot_page" => self.append_snapshot_page(args),
            "append_snapshot_manifest" => self.append_snapshot_manifest(args),
            "finish_snapshot" => self.finish_snapshot(args),
            "_worker_local_attachment_ids" => {
                let after = args
                    .get("after")
                    .filter(|value| !value.is_null())
                    .map(|value| {
                        value
                            .as_str()
                            .ok_or_else(invalid)?
                            .parse::<AttachmentId>()
                            .map_err(|_| invalid())
                    })
                    .transpose()?;
                let ids = self
                    .client()?
                    .local_attachment_ids(after, batch_limit(&args)?)
                    .map_err(core)?;
                Ok(
                    json!({"attachmentIds": ids.iter().map(ToString::to_string).collect::<Vec<_>>() }),
                )
            }
            _ => Err(unknown_command()),
        }
    }

    fn receive_cursor(&self) -> Result<Value, Failure> {
        Ok(json!({"cursor": self.client()?.receive_cursor().map_err(core)?.0.to_string()}))
    }

    fn apply_pending(&self, args: Value) -> Result<Value, Failure> {
        let report = self
            .client()?
            .apply_pending(batch_limit(&args)?)
            .map_err(core)?;
        Ok(
            json!({"applied": report.applied, "quarantined": report.quarantined, "superseded": report.superseded, "waitingForKeys": report.waiting_for_keys, "drained": report.drained, "snapshotRemaining": report.snapshot_remaining}),
        )
    }

    fn pending_outbox(&self, args: Value) -> Result<Value, Failure> {
        let envelopes = self
            .client()?
            .pending_outbox_batch(batch_limit(&args)?)
            .map_err(core)?;
        Ok(json!({"envelopes": envelopes}))
    }

    fn ack_outbox(&self, args: Value) -> Result<Value, Failure> {
        let envelope_id = required_string(&args, "envelopeId")?
            .parse::<EnvelopeId>()
            .map_err(|_| invalid())?;
        self.client()?.ack_outbox(envelope_id).map_err(core)?;
        Ok(json!({}))
    }

    fn ingest(&self, args: Value) -> Result<Value, Failure> {
        let cursor = parse_cursor(required_string(&args, "cursor")?)?;
        let envelope = args.get("envelope").ok_or_else(invalid)?;
        let envelope_json = serde_json::to_vec(envelope).map_err(|_| invalid())?;
        let result = self
            .client()?
            .ingest_raw(&envelope_json, cursor)
            .map_err(core)?;
        Ok(ingest_result_view(result))
    }

    fn ingest_batch(&self, args: Value) -> Result<Value, Failure> {
        let events = args
            .get("events")
            .and_then(Value::as_array)
            .filter(|events| !events.is_empty() && events.len() <= MAX_REPLAY_PAGE)
            .ok_or_else(invalid)?;
        let records = events
            .iter()
            .map(|event| {
                let cursor = parse_replay_cursor(required_string(event, "cursor")?)?;
                let envelope = event.get("envelope").ok_or_else(invalid)?;
                Ok(RawReplayRecord {
                    cursor,
                    envelope_json: serde_json::to_vec(envelope).map_err(|_| invalid())?,
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        let report = self.client()?.ingest_raw_batch(&records).map_err(core)?;
        Ok(json!({
            "journaled": report.journaled,
            "duplicate": report.duplicate,
            "quarantined": report.quarantined,
            "receiveCursor": report.receive_cursor.0.to_string(),
        }))
    }

    fn sync_progress(&self) -> Result<Value, Failure> {
        let progress = self.client()?.replay_progress().map_err(core)?;
        let mut result = json!({
            "receivedThrough": progress.received_through.0.to_string(),
            "processedThrough": progress.processed_through.0.to_string(),
            "waitingForKeys": progress.waiting_for_keys.to_string(),
        });
        if progress.received_through.0 > progress.processed_through.0 {
            let block = match self.client()?.history_block().map_err(core)? {
                Some(peppy_client_core::HistoryBlock::Withheld) => Some("withheld"),
                Some(peppy_client_core::HistoryBlock::Repairing) => Some("repairing"),
                Some(peppy_client_core::HistoryBlock::Failed) => Some("failed"),
                None => None,
            };
            if let Some(block) = block {
                result["historyBlock"] = json!(block);
            }
        }
        Ok(result)
    }

    fn key_status(&self) -> Result<Value, Failure> {
        let status = self.client()?.key_status().map_err(core)?;
        Ok(
            json!({"activeEpoch": status.active_epoch.map(|epoch| epoch.to_string()), "unlockedEpochs": status.unlocked_epochs.into_iter().map(|epoch| epoch.to_string()).collect::<Vec<_>>() }),
        )
    }

    fn activate_epoch(&self, args: Value) -> Result<Value, Failure> {
        let epoch = parse_u32(required_string(&args, "epoch")?)?;
        self.client()?.activate_epoch(epoch).map_err(core)?;
        Ok(json!({}))
    }

    fn seal_pending(&self, args: Value) -> Result<Value, Failure> {
        let sealed = self
            .client()?
            .seal_pending_batch(batch_limit(&args)?)
            .map_err(core)?;
        Ok(json!({"sealed": sealed}))
    }

    fn set_server_compaction_support(&self, args: Value) -> Result<Value, Failure> {
        let supported = args
            .get("supported")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?;
        let active = args.get("active").and_then(Value::as_bool).unwrap_or(false);
        json_result(
            self.client()?
                .set_server_compaction_state(supported, active)
                .map_err(core)?,
        )
    }

    fn compaction_backfill_step(&self, args: Value) -> Result<Value, Failure> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|limit| u32::try_from(limit).ok())
            .filter(|limit| *limit > 0)
            .ok_or_else(invalid)?;
        json_result(
            self.client()?
                .compaction_backfill_step_json(limit)
                .map_err(core)?,
        )
    }

    fn compaction_status(&self) -> Result<Value, Failure> {
        json_result(self.client()?.contact_sync_readiness_json().map_err(core)?)
    }

    fn sync_work_status(&self) -> Result<Value, Failure> {
        let status = self.client()?.sync_work_status().map_err(core)?;
        Ok(json!({
            "pendingSeal": status.pending_seal,
            "pendingApply": status.pending_apply,
            "pendingSnapshot": status.pending_snapshot,
        }))
    }

    fn begin_snapshot(&self, args: Value) -> Result<Value, Failure> {
        let high_water = parse_cursor(required_string(&args, "highWater")?)?;
        let record_count = parse_u64(required_string(&args, "recordCount")?)?;
        let purpose = match required_string(&args, "purpose")? {
            "bootstrap" => SnapshotPurpose::Resync,
            "restore" => SnapshotPurpose::Restore,
            _ => return Err(invalid()),
        };
        let generation = args
            .get("serverCompactionGeneration")
            .map(|value| parse_u64(value.as_str().ok_or_else(invalid)?))
            .transpose()?;
        let progress = self
            .client()?
            .begin_snapshot_with_compaction(high_water, record_count, purpose, generation)
            .map_err(core)?;
        Ok(snapshot_progress_view(progress))
    }

    fn begin_snapshot_manifest(&self, args: Value) -> Result<Value, Failure> {
        let high_water = parse_cursor(required_string(&args, "highWater")?)?;
        let record_count = parse_u64(required_string(&args, "recordCount")?)?;
        let generation = args
            .get("serverCompactionGeneration")
            .map(|value| parse_u64(value.as_str().ok_or_else(invalid)?))
            .transpose()?;
        self.client()?
            .begin_snapshot_with_manifest(high_water, record_count, generation)
            .map(snapshot_progress_view)
            .map_err(core)
    }

    fn snapshot_progress(&self) -> Result<Value, Failure> {
        Ok(
            json!({"progress": self.client()?.snapshot_progress().map_err(core)?.map(snapshot_progress_view)}),
        )
    }

    fn append_snapshot_page(&self, args: Value) -> Result<Value, Failure> {
        let generation = parse_u64(required_string(&args, "generation")?)?;
        let records = args
            .get("records")
            .and_then(Value::as_array)
            .filter(|records| !records.is_empty() && records.len() <= MAX_SNAPSHOT_PAGE)
            .ok_or_else(invalid)?;
        let records = records
            .iter()
            .map(|record| {
                let cursor = parse_cursor(required_string(record, "cursor")?)?;
                let envelope = record.get("envelope").ok_or_else(invalid)?;
                Ok(RawSnapshotRecord {
                    cursor,
                    envelope_json: serde_json::to_vec(envelope).map_err(|_| invalid())?,
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        let progress = self
            .client()?
            .append_snapshot_raw_page(generation, &records)
            .map_err(core)?;
        Ok(snapshot_progress_view(progress))
    }

    fn append_snapshot_manifest(&self, args: Value) -> Result<Value, Failure> {
        let generation = parse_u64(required_string(&args, "generation")?)?;
        let entries = args
            .get("entries")
            .and_then(Value::as_array)
            .filter(|entries| {
                !entries.is_empty()
                    && entries.len() <= peppy_client_core::MAX_SNAPSHOT_MANIFEST_PAGE
            })
            .ok_or_else(invalid)?;
        let entries = entries
            .iter()
            .map(|entry| {
                let flags = entry
                    .get("flags")
                    .and_then(Value::as_u64)
                    .filter(|flags| *flags <= 3)
                    .ok_or_else(invalid)?;
                Ok(peppy_client_core::SnapshotManifestEntry {
                    cursor: parse_cursor(required_string(entry, "cursor")?)?,
                    digest: hex_digest(required_string(entry, "digest")?)?,
                    has_compaction: flags & 1 != 0,
                    has_origin_tag: flags & 2 != 0,
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        self.client()?
            .append_snapshot_manifest(generation, &entries)
            .map(|result| json!({"progress": snapshot_progress_view(result.progress), "missing": result.missing}))
            .map_err(core)
    }

    fn finish_snapshot(&self, args: Value) -> Result<Value, Failure> {
        let generation = parse_u64(required_string(&args, "generation")?)?;
        let report = self.client()?.finish_snapshot(generation).map_err(core)?;
        Ok(
            json!({"journaled": report.journaled.to_string(), "duplicate": report.duplicate.to_string(), "quarantined": report.quarantined.to_string(), "receiveCursor": report.receive_cursor.to_string()}),
        )
    }
}

fn canonical_cursor(value: &str) -> Result<(), Failure> {
    if value == "0" || (!value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn change_seq(change: &DraftChange) -> &str {
    match change {
        DraftChange::Head { seq, .. }
        | DraftChange::BranchClosed { seq, .. }
        | DraftChange::Terminal { seq, .. } => seq,
    }
}

fn batch_limit(args: &Value) -> Result<usize, Failure> {
    let Some(limit) = args.get("limit") else {
        return Ok(MAX_BATCH);
    };
    let limit = limit.as_u64().ok_or_else(invalid)?;
    usize::try_from(limit)
        .ok()
        .filter(|limit| *limit <= MAX_BATCH)
        .ok_or_else(invalid)
}

fn required_string<'a>(args: &'a Value, name: &str) -> Result<&'a str, Failure> {
    args.get(name).and_then(Value::as_str).ok_or_else(invalid)
}

fn parse_cursor(value: &str) -> Result<Cursor, Failure> {
    Ok(Cursor(parse_u64(value)?))
}

fn parse_replay_cursor(value: &str) -> Result<Cursor, Failure> {
    let cursor = parse_cursor(value)?;
    (cursor.0 > 0).then_some(cursor).ok_or_else(invalid)
}

fn parse_u32(value: &str) -> Result<u32, Failure> {
    canonical_decimal(value)?.parse().map_err(|_| invalid())
}

fn parse_u64(value: &str) -> Result<u64, Failure> {
    canonical_decimal(value)?.parse().map_err(|_| invalid())
}

fn canonical_decimal(value: &str) -> Result<&str, Failure> {
    if value.is_empty()
        || (value.len() > 1 && value.starts_with('0'))
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    Ok(value)
}

fn json_result(value: String) -> Result<Value, Failure> {
    serde_json::from_str(&value).map_err(|_| core(peppy_client_core::Error::Database))
}

fn ingest_result_view(result: IngestResult) -> Value {
    match result {
        IngestResult::Journaled => json!({"state": "journaled"}),
        IngestResult::Duplicate => json!({"state": "duplicate"}),
        IngestResult::Quarantined(reason) => {
            json!({"state": "quarantined", "quarantineReason": format!("{reason:?}")})
        }
    }
}

fn snapshot_progress_view(progress: SnapshotProgress) -> Value {
    json!({
        "generation": progress.generation.to_string(),
        "highWater": progress.high_water.0.to_string(),
        "expectedRecords": progress.expected_records.to_string(),
        "receivedRecords": progress.received_records.to_string(),
        "lastCursor": progress.last_cursor.0.to_string(),
        "serverCompactionGeneration": progress.server_compaction_generation.map(|value| value.to_string(),),
        "manifest": progress.manifest,
    })
}

fn hex_digest(value: &str) -> Result<[u8; 32], Failure> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid());
    }
    let mut digest = [0; 32];
    let (pairs, []) = value.as_bytes().as_chunks::<2>() else {
        return Err(invalid());
    };
    for (index, pair) in pairs.iter().enumerate() {
        let high = (pair[0] as char).to_digit(16).ok_or_else(invalid)?;
        let low = (pair[1] as char).to_digit(16).ok_or_else(invalid)?;
        digest[index] = ((high << 4) | low) as u8;
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    #[test]
    fn draft_attachment_scope_accepts_conversation_and_rejects_extra_fields() {
        let mut fixture = open_core();
        let selected_id = peppy_client_core::AttachmentId::new();
        let other_id = peppy_client_core::AttachmentId::new();
        let client = fixture.core.client().unwrap();
        let selected = client
            .save_new_compose_draft(peppy_client_core::ComposeDraftUpdate {
                recipients: vec!["+14155552671".into()],
                attachment_ids: vec![selected_id],
                ..Default::default()
            })
            .unwrap();
        let other = client
            .save_new_compose_draft(peppy_client_core::ComposeDraftUpdate {
                recipients: vec!["+14155552672".into()],
                attachment_ids: vec![other_id],
                ..Default::default()
            })
            .unwrap();
        let conversation = selected.conversation_id;
        let scoped = response(
            &mut fixture.core,
            "_worker_draft_attachment_ids",
            json!({"conversationId": conversation}),
        );
        assert_eq!(scoped["value"]["attachmentIds"], json!([selected_id]));
        let full = response(&mut fixture.core, "_worker_draft_attachment_ids", json!({}));
        let all = full["value"]["attachmentIds"].as_array().unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.contains(&json!(selected_id)));
        assert!(all.contains(&json!(other_id)));

        let source = peppy_client_core::ConversationId::new();
        let connection =
            rusqlite::Connection::open(fixture._root.path().join("client.db")).unwrap();
        connection.execute_batch("PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\"; PRAGMA cipher_compatibility = 4;").unwrap();
        connection
            .execute(
                "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
                [source.to_string(), other.conversation_id.to_string()],
            )
            .unwrap();
        let redirected = response(
            &mut fixture.core,
            "_worker_draft_attachment_ids",
            json!({"conversationId": source}),
        );
        assert_eq!(redirected["value"]["attachmentIds"], json!([other_id]));
        let invalid = response(
            &mut fixture.core,
            "_worker_draft_attachment_ids",
            json!({"conversationId": conversation, "extra": true}),
        );
        assert_eq!(invalid["error"]["code"], "invalid-request");
    }

    #[test]
    fn manifest_commands_validate_flags_and_report_manifest_progress() {
        // Captured rows are sealed (and so listed as outbox envelopes) only once the vault is unlocked.
        let root = tempfile::tempdir().unwrap();
        let vault = peppy_client_core::VaultId::new();
        let profile = peppy_client_core::KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: root.path().join("client.db"),
                vault_id: vault,
                device_id: peppy_client_core::DeviceId::new(),
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        client.unlock(&profile, &header, "passphrase").unwrap();
        let mut owned = BrowserCore::new(root.path().to_owned());
        owned.client = Some(client);
        let core = &mut owned;
        let digest: String = {
            let client = core.client.as_ref().unwrap();
            client
                .capture_incoming(peppy_client_core::IncomingSms {
                    conversation_id: None,
                    sender_address: "+15550004444".into(),
                    body: "held record".into(),
                    provider_message_id: Some("held-1".into()),
                    imported: false,
                })
                .unwrap();
            let envelope = client.pending_outbox().unwrap().remove(0);
            client
                .ingest(&envelope, peppy_client_core::Cursor(1))
                .unwrap();
            envelope
                .wire_digest()
                .unwrap()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        // An unflagged entry for a held plain record verifies through the command.
        let begin = response(
            core,
            "begin_snapshot_manifest",
            json!({"highWater": "1", "recordCount": "1"}),
        );
        assert_eq!(begin["value"]["manifest"], true);
        let generation = begin["value"]["generation"].clone();
        let page = response(
            core,
            "append_snapshot_manifest",
            json!({"generation": generation, "entries": [{"cursor": "1", "digest": digest, "flags": 0}]}),
        );
        assert_eq!(page["value"]["missing"], 0);
        // Each header flag reaches the core: a flagged entry never verifies, so it is missing.
        for flags in [1, 2] {
            let begin = response(
                core,
                "begin_snapshot_manifest",
                json!({"highWater": "1", "recordCount": "1"}),
            );
            let generation = begin["value"]["generation"].clone();
            let page = response(
                core,
                "append_snapshot_manifest",
                json!({"generation": generation, "entries": [{"cursor": "1", "digest": digest, "flags": flags}]}),
            );
            assert_eq!(
                page["value"]["missing"], 1,
                "flags {flags} must reach the core"
            );
        }
        // Only 0..=3 are valid, and digests must be lowercase hex.
        let rejected = [
            json!({"cursor": "1", "digest": digest, "flags": 4}),
            json!({"cursor": "1", "digest": "AA".repeat(32), "flags": 0}),
        ];
        for entry in rejected {
            let result = response(
                core,
                "append_snapshot_manifest",
                json!({"generation": generation, "entries": [entry]}),
            );
            assert_eq!(result["error"]["code"], "invalid-request");
        }
        let refused = response(
            core,
            "begin_snapshot_manifest",
            json!({"highWater": "2000000", "recordCount": "1000001"}),
        );
        // Above the transport ceiling (MAX_SNAPSHOT_RECORDS = 1_000_000) the core refuses with its own code.
        assert_eq!(refused["error"]["code"], "snapshot-too-large");
        assert_eq!(
            response(
                core,
                "begin_snapshot",
                json!({"highWater": "1", "recordCount": "1", "purpose": "bootstrap"})
            )["value"]["manifest"],
            false
        );
    }

    #[test]
    fn manifest_hex_digest_rejects_noncanonical_input() {
        assert_eq!(super::hex_digest(&"00".repeat(32)).unwrap(), [0; 32]);
        assert!(super::hex_digest(&"AA".repeat(32)).is_err());
        assert!(super::hex_digest("0").is_err());
        assert!(super::hex_digest(&"gg".repeat(32)).is_err());
    }
    use super::*;
    use peppy_crypto::{create_vault_check_header, derive_root_key};

    #[test]
    fn unsynced_send_failure_includes_the_prepared_revision() {
        let failure = draft_send_failure(CoreError::DraftNotSynced, 8);
        assert_eq!(failure.code, "draft-not-synced");
        assert_eq!(failure.current_revision.as_deref(), Some("8"));
    }

    #[test]
    fn draft_cleared_by_send_maps_exact_revision() {
        let failure = core(CoreError::DraftClearedBySend {
            current_revision: 17,
        });
        assert_eq!(failure.code, "draft-cleared-by-send");
        assert_eq!(failure.current_revision.as_deref(), Some("17"));
    }

    #[test]
    fn begin_send_rejects_mismatched_accepted_receipt_revision() {
        let fixture = open_core();
        let revision = uuid::Uuid::new_v4();
        let result = fixture.core.draft_sync_command(
            "_worker_draft_record_push",
            json!({
                "draftId": peppy_client_core::DraftId::new().to_string(),
                "revisionId": revision.to_string(),
                "baseRevisionId": null,
                "outcome": {
                    "kind": "accepted", "branchId": uuid::Uuid::new_v4().to_string(),
                    "revisionId": uuid::Uuid::new_v4().to_string(),
                    "expiresAtMs": 1000, "conflict": false, "duplicate": false
                }
            }),
        );
        assert_eq!(result.unwrap_err().code, "invalid-request");
    }

    #[test]
    fn review_scan_worker_rejects_invalid_inputs_without_advancing_cursor() {
        let mut fixture = open_core();
        let candidates = response(
            &mut fixture.core,
            "_worker_draft_review_scan_candidates",
            json!({}),
        );
        assert_eq!(candidates["value"]["candidates"], json!([]));
        for args in [
            json!({"candidates":[{"draftId":"bad","branchId":uuid::Uuid::new_v4().to_string(),"revisionId":uuid::Uuid::new_v4().to_string()}],"heads":[]}),
            json!({"candidates":[],"heads":[{"kind":"terminal"}]}),
        ] {
            let result = response(&mut fixture.core, "_worker_draft_finish_review_scan", args);
            assert_eq!(result["error"]["code"], "invalid-request");
        }
        let cursor = response(&mut fixture.core, "_worker_draft_sync_cursor", json!({}));
        assert_eq!(cursor["value"]["cursor"], "0");
    }

    #[test]
    fn begin_send_refuses_an_older_intent_without_destroying_it() {
        assert_successor_receipt(false, false, true);
    }

    #[test]
    fn begin_send_accepts_successor_after_reopen() {
        assert_successor_receipt(true, false, true);
    }

    #[test]
    fn begin_send_duplicate_receipt_preserves_matching_terminal() {
        assert_successor_receipt(false, true, true);
    }

    #[test]
    fn begin_send_legacy_receipt_does_not_retire_intent() {
        assert_successor_receipt(false, false, false);
    }

    #[test]
    fn begin_send_reports_durable_review_marker() {
        use peppy_client_core::ComposeDraftUpdate;

        let root = tempfile::tempdir().unwrap();
        let vault = peppy_client_core::VaultId::new();
        let device = peppy_client_core::DeviceId::new();
        let open = || {
            Client::open(
                ClientConfig {
                    database_path: root.path().join("client.db"),
                    vault_id: vault,
                    device_id: device,
                },
                DatabaseKey::new(&[7; 32]).unwrap(),
            )
            .unwrap()
        };
        let profile = peppy_client_core::KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        let client = open();
        client.unlock(&profile, &header, "passphrase").unwrap();
        let draft = client
            .save_new_compose_draft(ComposeDraftUpdate {
                group_name: None,
                text: "review".into(),
                recipients: vec!["+14155552671".into()],
                attachment_ids: vec![],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: peppy_client_core::DeviceId::new(),
                    subscription_id: "sim".into(),
                }),
            })
            .unwrap();
        let push = client.pending_draft_pushes().unwrap().remove(0);
        let branch = uuid::Uuid::new_v4();
        client
            .record_draft_push(
                draft.draft_id,
                push.revision_id,
                peppy_client_core::DraftPushOutcome::Accepted {
                    branch_id: branch,
                    expires_at_ms: 1000,
                    conflict: true,
                },
            )
            .unwrap();
        drop(client);
        let client = open();
        client.unlock(&profile, &header, "passphrase").unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        core.client = Some(client);
        let result = response(
            &mut core,
            "_worker_draft_begin_send",
            json!({"draftId": draft.draft_id.to_string(), "expectedRevision": draft.revision.to_string()}),
        );
        assert_eq!(result["error"]["code"], "draft-review-required");
        let candidates = response(&mut core, "_worker_draft_review_scan_candidates", json!({}));
        assert_eq!(
            candidates["value"]["candidates"].as_array().unwrap().len(),
            1
        );
        let fence = candidates["value"]["candidates"][0]["scanFence"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(hex_digest(&fence).is_ok());
        let head = json!({
            "kind": "head", "seq": "1", "draft_id": draft.draft_id.to_string(),
            "branch_id": branch.to_string(), "revision_id": push.revision_id.to_string(),
            "parent_revision_id": null, "producer_device_id": device.to_string(),
            "sealed_record": URL_SAFE_NO_PAD.encode(push.sealed_record),
            "attachment_ids": [], "expires_at": "2030-01-01T00:00:00Z",
            "accepted_at": "2030-01-01T00:00:00Z"
        });
        for token in [
            json!(null),
            json!(""),
            json!("0".repeat(63)),
            json!("A".repeat(64)),
            json!("g".repeat(64)),
            json!(1),
        ] {
            let mut invalid_candidates = candidates["value"]["candidates"].clone();
            invalid_candidates[0]["scanFence"] = token;
            let result = response(
                &mut core,
                "_worker_draft_finish_review_scan",
                json!({
                    "candidates": invalid_candidates, "heads": [head]
                }),
            );
            assert_eq!(result["error"]["code"], "invalid-request");
            assert!(
                core.client
                    .as_ref()
                    .unwrap()
                    .draft_send_review_required(draft.draft_id)
                    .unwrap()
            );
            assert_eq!(
                core.client.as_ref().unwrap().draft_sync_cursor().unwrap(),
                "0"
            );
        }
        let mut missing = candidates["value"]["candidates"].clone();
        missing[0].as_object_mut().unwrap().remove("scanFence");
        let result = response(
            &mut core,
            "_worker_draft_finish_review_scan",
            json!({
                "candidates": missing, "heads": [head]
            }),
        );
        assert_eq!(result["error"]["code"], "invalid-request");
        let mut stale_fence = candidates["value"]["candidates"].clone();
        stale_fence[0]["scanFence"] = json!(if fence == "0".repeat(64) {
            "1".repeat(64)
        } else {
            "0".repeat(64)
        });
        let result = response(
            &mut core,
            "_worker_draft_finish_review_scan",
            json!({
                "candidates": stale_fence, "heads": [head]
            }),
        );
        assert_eq!(result["ok"], true);
        assert!(
            core.client
                .as_ref()
                .unwrap()
                .draft_send_review_required(draft.draft_id)
                .unwrap()
        );
        assert_eq!(
            core.client.as_ref().unwrap().draft_sync_cursor().unwrap(),
            "0"
        );
        core.client
            .as_ref()
            .unwrap()
            .apply_draft_changes(vec![], "1")
            .unwrap();
        let stale = response(
            &mut core,
            "_worker_draft_finish_review_scan",
            json!({
                "candidates": candidates["value"]["candidates"], "heads": [head]
            }),
        );
        assert_eq!(stale["ok"], true);
        assert!(
            core.client
                .as_ref()
                .unwrap()
                .draft_send_review_required(draft.draft_id)
                .unwrap()
        );
        assert_eq!(
            core.client.as_ref().unwrap().draft_sync_cursor().unwrap(),
            "1"
        );
        let candidates = response(&mut core, "_worker_draft_review_scan_candidates", json!({}));
        assert_ne!(candidates["value"]["candidates"][0]["scanFence"], fence);
        for seq in ["", "0", "01", "9223372036854775808", "-1"] {
            let mut invalid_head = head.clone();
            invalid_head["seq"] = json!(seq);
            let result = response(
                &mut core,
                "_worker_draft_finish_review_scan",
                json!({
                    "candidates": candidates["value"]["candidates"], "heads": [invalid_head]
                }),
            );
            assert_eq!(result["error"]["code"], "invalid-request", "{seq:?}");
            let client = core.client.as_ref().unwrap();
            assert!(client.draft_send_review_required(draft.draft_id).unwrap());
            assert_eq!(client.draft_sync_cursor().unwrap(), "1");
        }
        let finished = response(
            &mut core,
            "_worker_draft_finish_review_scan",
            json!({
                "candidates": candidates["value"]["candidates"], "heads": [head]
            }),
        );
        assert_eq!(finished["ok"], true, "{finished}");
        assert!(
            !core
                .client
                .as_ref()
                .unwrap()
                .draft_send_review_required(draft.draft_id)
                .unwrap()
        );
        assert_eq!(
            core.client.as_ref().unwrap().draft_sync_cursor().unwrap(),
            "1"
        );
    }

    fn assert_successor_receipt(reopen: bool, duplicate: bool, has_receipt_revision: bool) {
        use peppy_client_core::{ComposeDraftUpdate, DraftPushOutcome};

        let root = tempfile::tempdir().unwrap();
        let vault = peppy_client_core::VaultId::new();
        let device = peppy_client_core::DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: root.path().join("client.db"),
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        let profile = peppy_client_core::KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        client.unlock(&profile, &header, "passphrase").unwrap();
        crate::test_support::settle_setup_capability(&client, &profile, "passphrase");
        let mut core = BrowserCore::new(root.path().to_owned());
        core.client = Some(client);
        let client = core.client.as_ref().unwrap();
        let route = GatewayRoute::Carrier {
            gateway_device_id: peppy_client_core::DeviceId::new(),
            subscription_id: "sim".into(),
        };
        let update = |text: &str| ComposeDraftUpdate {
            group_name: None,
            text: text.into(),
            recipients: vec!["+14155552671".into()],
            attachment_ids: vec![],
            route: Some(route.clone()),
        };
        let first = client.save_new_compose_draft(update("first")).unwrap();
        let push = client.pending_draft_pushes().unwrap().remove(0);
        let branch = uuid::Uuid::new_v4();
        client
            .record_draft_push(
                push.draft_id,
                push.revision_id,
                DraftPushOutcome::Accepted {
                    branch_id: branch,
                    expires_at_ms: 1000,
                    conflict: false,
                },
            )
            .unwrap();
        let args = |revision: u64| json!({"draftId": first.draft_id.to_string(), "expectedRevision": revision.to_string()});
        let original = response(&mut core, "_worker_draft_begin_send", args(first.revision));
        assert_eq!(original["ok"], true);
        let edited = core
            .client
            .as_ref()
            .unwrap()
            .save_compose_draft(first.draft_id, first.revision, update("edited"))
            .unwrap();
        let refused = response(&mut core, "_worker_draft_begin_send", args(edited.revision));
        assert_eq!(refused["error"]["code"], "draft-earlier-send-unconfirmed");
        let retained = core
            .client
            .as_ref()
            .unwrap()
            .begin_draft_send(first.draft_id, edited.revision, None)
            .unwrap()
            .remote
            .unwrap();
        assert_eq!(
            retained.command_id.to_string(),
            original["value"]["remote"]["commandId"].as_str().unwrap()
        );
        let successor = core
            .client
            .as_ref()
            .unwrap()
            .pending_draft_pushes()
            .unwrap()
            .remove(0);
        for revision in ["invalid".to_owned(), uuid::Uuid::new_v4().to_string()] {
            let rejected = response(
                &mut core,
                "_worker_draft_record_push",
                json!({
                    "draftId": first.draft_id.to_string(), "revisionId": successor.revision_id.to_string(),
                    "baseRevisionId": successor.base_revision_id.unwrap().to_string(),
                    "outcome": {"kind":"accepted", "branchId":branch.to_string(), "revisionId":revision,
                        "expiresAtMs":1000, "conflict":false, "duplicate":false}
                }),
            );
            assert_eq!(rejected["error"]["code"], "invalid-request");
            let refused = response(&mut core, "_worker_draft_begin_send", args(edited.revision));
            assert_eq!(refused["error"]["code"], "draft-earlier-send-unconfirmed");
        }
        let mut outcome = json!({"kind": "accepted", "branchId": branch.to_string(),
            "expiresAtMs": 1000, "conflict": false, "duplicate": duplicate});
        if has_receipt_revision {
            outcome["revisionId"] = json!(successor.revision_id.to_string());
        }
        let recorded = response(
            &mut core,
            "_worker_draft_record_push",
            json!({
                "draftId": first.draft_id.to_string(),
                "revisionId": successor.revision_id.to_string(),
                "baseRevisionId": successor.base_revision_id.unwrap().to_string(),
                "outcome": outcome
            }),
        );
        assert_eq!(recorded["ok"], true);
        if !has_receipt_revision {
            let refused = response(&mut core, "_worker_draft_begin_send", args(edited.revision));
            assert_eq!(refused["error"]["code"], "draft-earlier-send-unconfirmed");
            return;
        }
        if duplicate {
            let client = core.client.as_ref().unwrap();
            client
                .apply_draft_changes(
                    vec![RemoteDraftChange::Terminal {
                        draft_id: first.draft_id,
                        reason: DraftTerminalReasonCore::Sent,
                        command_id: Some(retained.command_id),
                    }],
                    "1",
                )
                .unwrap();
            let pending = client.pending_outbox().unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].command_id, Some(retained.command_id));
            return;
        }
        if reopen {
            drop(core.client.take());
            let reopened = Client::open(
                ClientConfig {
                    database_path: root.path().join("client.db"),
                    vault_id: vault,
                    device_id: device,
                },
                DatabaseKey::new(&[7; 32]).unwrap(),
            )
            .unwrap();
            reopened.unlock(&profile, &header, "passphrase").unwrap();
            core.client = Some(reopened);
        }
        let accepted = response(&mut core, "_worker_draft_begin_send", args(edited.revision));
        assert_eq!(accepted["ok"], true, "{accepted}");
        assert_ne!(
            accepted["value"]["remote"]["commandId"],
            original["value"]["remote"]["commandId"]
        );
    }

    struct CoreFixture {
        _root: tempfile::TempDir,
        core: BrowserCore,
    }

    fn open_core() -> CoreFixture {
        let root = tempfile::tempdir().unwrap();
        let vault = peppy_client_core::VaultId::new();
        let device = peppy_client_core::DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: root.path().join("client.db"),
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        core.client = Some(client);
        CoreFixture { _root: root, core }
    }

    fn response(core: &mut BrowserCore, command: &str, args: Value) -> Value {
        serde_json::from_str(&core.dispatch(&json!({"command": command, "args": args}).to_string()))
            .unwrap()
    }

    fn linked_reply_prepare(
        stored_recipients: Vec<String>,
        stale: bool,
    ) -> (Value, u64, u64, u64, Vec<String>) {
        use peppy_client_core::{ComposeDraftUpdate, DeviceId, LinkedReplyFixture, VaultId};

        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let gateway = DeviceId::new();
        let profile = peppy_client_core::KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: root.path().join("client.db"),
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        client.unlock(&profile, &header, "passphrase").unwrap();
        crate::test_support::settle_setup_capability(&client, &profile, "passphrase");
        let fixture = LinkedReplyFixture::new(
            &client,
            &profile,
            &header,
            "passphrase",
            DatabaseKey::new(&[8; 32]).unwrap(),
            root.path().join("gateway.db"),
            gateway,
            None,
        )
        .unwrap();
        let group = client
            .linked_group(fixture.conversation_id)
            .unwrap()
            .unwrap();
        let draft = client
            .create_compose_draft(Some(fixture.conversation_id))
            .unwrap();
        let draft = client
            .save_compose_draft(
                draft.draft_id,
                draft.revision,
                ComposeDraftUpdate {
                    text: "reply".into(),
                    recipients: stored_recipients.clone(),
                    route: Some(GatewayRoute::Carrier {
                        gateway_device_id: gateway,
                        subscription_id: "sim-1".into(),
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        core.client = Some(client);
        core.device_id = Some(device);
        let context = response(
            &mut core,
            "_worker_apply_server_context",
            json!({
                "connection": "connected",
                "devices": {"devices": [
                    {"device_id": device, "role": "device", "revoked": false},
                    {"device_id": gateway, "role": "gateway", "revoked": false}
                ]},
                "capabilities": {"capabilities": [
                    {"device_id": gateway, "simulator": false, "capabilities": {"sims": [
                        {"subscription_id": "sim-1", "sms": "available", "mms": "available", "mms_content_version": 2}
                    ]}}
                ]}
            }),
        );
        assert_eq!(context["ok"], true, "{context}");
        let result = response(
            &mut core,
            "_worker_draft_prepare_send",
            json!({"input": {
                "id": draft.draft_id.to_string(),
                "conversationId": fixture.conversation_id.to_string(),
                "text": "reply",
                "recipientIds": stored_recipients,
                "attachmentIds": [],
                "gatewayId": gateway.to_string(),
                "simId": "sim-1",
                "expectedRevision": draft.revision.to_string(),
                "expectedMemberRevision": if stale { "0".to_owned() } else { group.member_revision.to_string() }
            }}),
        );
        let current_revision = core
            .client()
            .unwrap()
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .revision;
        (
            result,
            draft.revision,
            current_revision,
            group.member_revision,
            group.members,
        )
    }

    #[test]
    fn worker_prepare_linked_reply_refuses_changed_members_as_json() {
        let (result, revision, current_revision, member_revision, roster) =
            linked_reply_prepare(vec!["+14155552671".into()], true);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["value"],
            json!({
                "accepted": false,
                "status": "failed-before-submit",
                "reason": "members_changed",
                "revision": revision.to_string(),
                "group": {"members": roster, "memberRevision": member_revision.to_string()}
            })
        );
        assert_eq!(current_revision, revision);
    }

    #[test]
    fn worker_prepare_linked_reply_with_empty_recipients_returns_roster() {
        let (result, _, _, _, roster) = linked_reply_prepare(vec![], false);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["value"]["recipientIds"], json!(roster));
    }

    #[test]
    fn rejects_lossy_sync_numbers_and_oversized_batches() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        for cursor in [json!(1), json!("01"), json!("18446744073709551616")] {
            let result = response(core, "ingest", json!({"cursor": cursor, "envelope": {}}));
            assert_eq!(result["error"]["code"], "invalid-request");
        }
        let result = response(core, "pending_outbox", json!({"limit": 1001}));
        assert_eq!(result["error"]["code"], "invalid-request");
    }

    #[test]
    fn replay_head_requires_a_canonical_cursor_and_accepts_empty_head() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        assert_eq!(
            response(
                core,
                "_worker_observe_replay_head",
                json!({"highWaterCursor": "0"})
            )["value"],
            json!({})
        );
        assert_eq!(
            response(
                core,
                "_worker_observe_replay_head",
                json!({"highWaterCursor": "01"})
            )["error"]["code"],
            "invalid-request"
        );
    }

    #[test]
    fn raw_malformed_records_quarantine_without_blocking_contiguous_cursor() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        assert_eq!(
            response(core, "ingest", json!({"cursor": "2", "envelope": {}}))["value"]["state"],
            "quarantined"
        );
        assert_eq!(
            response(core, "receive_cursor", json!({}))["value"]["cursor"],
            "0"
        );
        assert_eq!(
            response(core, "ingest", json!({"cursor": "1", "envelope": {}}))["value"]["state"],
            "quarantined"
        );
        assert_eq!(
            response(core, "receive_cursor", json!({}))["value"]["cursor"],
            "2"
        );
    }

    #[test]
    fn ingest_batch_quarantines_malformed_records_and_reports_the_contiguous_frontier() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        let result = response(
            core,
            "ingest_batch",
            json!({"events": [
                {"cursor": "2", "envelope": {}},
                {"cursor": "3", "envelope": {}}
            ]}),
        );
        assert_eq!(
            result["value"],
            json!({
                "journaled": 0,
                "duplicate": 0,
                "quarantined": 2,
                "receiveCursor": "0"
            })
        );

        let result = response(
            core,
            "ingest_batch",
            json!({"events": [{"cursor": "1", "envelope": {}}]}),
        );
        assert_eq!(result["value"]["receiveCursor"], "3");
    }

    #[test]
    fn ingest_batch_conflict_rolls_back_the_entire_page() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        assert_eq!(
            response(
                core,
                "ingest_batch",
                json!({"events": [{"cursor": "2", "envelope": {}}]}),
            )["ok"],
            true
        );

        let result = response(
            core,
            "ingest_batch",
            json!({"events": [
                {"cursor": "1", "envelope": {}},
                {"cursor": "2", "envelope": []}
            ]}),
        );
        assert_eq!(result["error"]["code"], "core");
        assert_eq!(
            response(core, "receive_cursor", json!({}))["value"]["cursor"],
            "0"
        );

        let result = response(
            core,
            "ingest_batch",
            json!({"events": [{"cursor": "1", "envelope": {}}]}),
        );
        assert_eq!(result["value"]["receiveCursor"], "2");
    }

    #[test]
    fn ingest_batch_rejects_noncanonical_cursors_and_out_of_bounds_event_counts() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        for cursor in [
            json!(1),
            json!("01"),
            json!("0"),
            json!("18446744073709551616"),
        ] {
            let result = response(
                core,
                "ingest_batch",
                json!({"events": [{"cursor": cursor, "envelope": {}}]}),
            );
            assert_eq!(result["error"]["code"], "invalid-request");
        }

        let events = (1..=201)
            .map(|cursor| json!({"cursor": cursor.to_string(), "envelope": {}}))
            .collect::<Vec<_>>();
        let result = response(core, "ingest_batch", json!({"events": events}));
        assert_eq!(result["error"]["code"], "invalid-request");
    }

    #[test]
    fn sync_progress_returns_decimal_string_dto() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        assert_eq!(
            response(core, "sync_progress", json!({}))["value"],
            json!({
                "receivedThrough": "0",
                "processedThrough": "0",
                "waitingForKeys": "0"
            })
        );
    }

    #[test]
    fn sync_progress_reports_history_block_only_for_a_blocked_gap() {
        let mut fixture = open_core();
        let db = rusqlite::Connection::open(fixture._root.path().join("client.db")).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";
             INSERT INTO journal(cursor,key_epoch,wire,status,reason,historical)
             VALUES(1,1,X'00','pending','snapshot_rcs_isolated',1);
             INSERT OR REPLACE INTO metadata(k,v) VALUES('receive_cursor','1'),('processed_cursor','0');",
        )
        .unwrap();
        let progress =
            |core: &mut BrowserCore| response(core, "sync_progress", json!({}))["value"].clone();
        assert_eq!(progress(&mut fixture.core)["historyBlock"], "withheld");

        db.execute(
            "INSERT INTO metadata(k,v) VALUES('contact_repair_required','1')",
            [],
        )
        .unwrap();
        assert_eq!(progress(&mut fixture.core)["historyBlock"], "repairing");

        db.execute("DELETE FROM metadata WHERE k='contact_repair_required'", [])
            .unwrap();
        db.execute(
            "INSERT INTO projection_generations(generation,high_water,state) VALUES(1,1,'failed')",
            [],
        )
        .unwrap();
        assert_eq!(progress(&mut fixture.core)["historyBlock"], "failed");

        db.execute("UPDATE journal SET reason=NULL WHERE cursor=1", [])
            .unwrap();
        assert!(progress(&mut fixture.core).get("historyBlock").is_none());
        db.execute("UPDATE metadata SET v='1' WHERE k='processed_cursor'", [])
            .unwrap();
        assert!(progress(&mut fixture.core).get("historyBlock").is_none());
    }

    #[test]
    fn stages_raw_snapshot_records_and_preserves_restore_guard_on_rejection() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        let started = response(
            core,
            "begin_snapshot",
            json!({"highWater": "1", "recordCount": "1", "purpose": "bootstrap"}),
        );
        assert_eq!(started["value"]["generation"], "1");
        let appended = response(
            core,
            "append_snapshot_page",
            json!({"generation": "1", "records": [{"cursor": "1", "envelope": {}}]}),
        );
        assert_eq!(appended["value"]["receivedRecords"], "1");
        assert_eq!(
            response(core, "finish_snapshot", json!({"generation": "1"}))["ok"],
            true
        );
        assert_eq!(
            response(
                core,
                "append_snapshot_page",
                json!({"generation": "1", "records": [{"cursor": "1", "envelope": {}}]})
            )["error"]["code"],
            "core"
        );

        let rejected = response(
            core,
            "begin_snapshot",
            json!({"highWater": "0", "recordCount": "1", "purpose": "restore"}),
        );
        assert_eq!(rejected["error"]["code"], "core");
        assert!(core.client().unwrap().restore_guarded().unwrap());
    }

    #[test]
    fn sealed_outbox_retries_are_stable_until_acknowledged() {
        let root = tempfile::tempdir().unwrap();
        let vault = peppy_client_core::VaultId::new();
        let device = peppy_client_core::DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_owned());
        assert_eq!(
            response(
                &mut core,
                "open",
                json!({"vaultId": vault, "deviceId": device, "databaseKey": vec![7; 32], "origin": "https://peppy.test/", "deviceRole": "device"})
            )["ok"],
            true
        );
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        assert_eq!(
            response(
                &mut core,
                "unlock",
                json!({"profile": profile, "header": header, "passphrase": "passphrase"})
            )["ok"],
            true
        );
        crate::test_support::settle_setup_capability(
            core.client().unwrap(),
            &profile,
            "passphrase",
        );
        assert_eq!(
            response(
                &mut core,
                "set_host_context",
                json!({"connection": "connected", "origin": "https://peppy.test/", "deviceRole": "device", "gateways": [{"id": device, "name": "Gateway", "simId": "sim-1", "online": true, "simulated": true, "supportsSms": true, "supportsMms": true}]})
            )["ok"],
            true
        );
        let draft = response(
            &mut core,
            "save_draft",
            json!({"id": "", "conversationId": "", "text": "hello", "recipientIds": ["+15555550100"], "attachmentIds": [], "gatewayId": device, "simId": "sim-1", "expectedRevision": "0"}),
        );
        assert_eq!(
            response(
                &mut core,
                "send_draft",
                json!({"id": draft["value"]["id"], "conversationId": draft["value"]["conversationId"], "text": draft["value"]["text"], "recipientIds": draft["value"]["recipientIds"], "attachmentIds": draft["value"]["attachmentIds"], "gatewayId": device, "simId": "sim-1", "expectedRevision": draft["value"]["revision"]})
            )["ok"],
            true
        );
        let first = response(&mut core, "pending_outbox", json!({"limit": 1}));
        let retry = response(&mut core, "pending_outbox", json!({"limit": 1}));
        assert_eq!(first["value"]["envelopes"], retry["value"]["envelopes"]);
        let envelope_id = first["value"]["envelopes"][0]["envelope_id"].clone();
        assert_eq!(
            response(&mut core, "ack_outbox", json!({"envelopeId": envelope_id}))["ok"],
            true
        );
        assert!(
            response(&mut core, "pending_outbox", json!({"limit": 1}))["value"]["envelopes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn apply_pending_reports_superseded_rows_for_the_scheduler() {
        let mut fixture = open_core();
        let vault = peppy_client_core::VaultId::new();
        let client = Client::open(
            ClientConfig {
                database_path: fixture._root.path().join("superseded.db"),
                vault_id: vault,
                device_id: peppy_client_core::DeviceId::new(),
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        client.unlock(&profile, &header, "passphrase").unwrap();
        client.set_server_compaction_state(true, true).unwrap();
        client
            .set_app_muted(
                &peppy_client_core::DeviceId::new().to_string(),
                "pkg",
                "App",
                true,
            )
            .unwrap();
        let envelope = client
            .pending_outbox()
            .unwrap()
            .into_iter()
            .find(|envelope| envelope.compaction.is_some())
            .unwrap();
        client
            .ingest(&envelope, peppy_client_core::Cursor(1))
            .unwrap();
        let db = rusqlite::Connection::open(fixture._root.path().join("superseded.db")).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";
             UPDATE journal SET status='pending',reason=NULL WHERE cursor=1;
             INSERT INTO projection_generations(generation,high_water,state) VALUES(1,1,'promoted');",
        ).unwrap();
        fixture.core.client = Some(client);
        let result = response(&mut fixture.core, "apply_pending", json!({"limit": 10}));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["value"]["superseded"], 1, "{result}");
    }

    #[test]
    fn compaction_adapter_records_server_state_and_exposes_bounded_backfill() {
        let mut fixture = open_core();
        let core = &mut fixture.core;
        let state = response(
            core,
            "set_server_compaction_support",
            json!({"supported": true, "active": true}),
        );
        assert_eq!(state["ok"], true);
        assert!(response(core, "compaction_status", json!({}))["value"].is_object());
        assert_eq!(
            response(core, "sync_work_status", json!({}))["value"]["pendingApply"],
            false
        );
        let step = response(core, "compaction_backfill_step", json!({"limit": 1}));
        assert_eq!(step["ok"], true);
        assert!(step["value"].get("backfill_complete").is_some());
        assert_eq!(
            response(core, "compaction_backfill_step", json!({"limit": 0}))["error"]["code"],
            "invalid-request"
        );
    }
}
