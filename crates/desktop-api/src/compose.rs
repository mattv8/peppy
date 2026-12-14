//! Shared local draft composition policy for native and browser hosts.
use crate::{
    DraftView, GatewayAvailability, GatewayView, GroupRefusalView, SendRecoveryKind,
    SendResultView, draft_view, group_refusal_view,
    mms_plan::{MmsImage, MmsPlan, MmsPlanError, plan_mms},
    send_recovery_view,
};
use peppy_client_core::{
    AttachmentId, AttachmentInfo, Client, CommandId, ComposeDraft, ComposeDraftUpdate,
    ComposeSendOptions, ConversationId, DeviceId, Direction, DraftId, DraftSendParts,
    Error as CoreError, GatewayRoute, GroupDraftSend, GroupLinkState, LinkedGroupRefusal,
    LinkedGroupSendCheck, Message, MessageId, SendRefusalReason, Transport, compose_transport,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::str::FromStr;

const MAX_ATTACHMENTS: usize = 10;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_RECIPIENTS: usize = 20;
const FALLBACK_MMS_MAX_BYTES: u64 = 300 * 1024;

/// Selects the exact reported gateway/SIM without treating unknown presence as offline.
pub fn find_route<'a>(
    gateways: &'a [GatewayView],
    gateway_id: &str,
    sim_id: &str,
) -> Option<&'a GatewayView> {
    gateways.iter().find(|gateway| {
        gateway.id == gateway_id && gateway.sim_id == sim_id && !gateway.sim_id.is_empty()
    })
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftInput {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub recipient_ids: Vec<String>,
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    #[serde(default)]
    pub gateway_id: Option<String>,
    #[serde(default)]
    pub sim_id: Option<String>,
    #[serde(default)]
    pub expected_revision: String,
    /// Group name for a draft to two or more members; carried into a create request only.
    #[serde(default)]
    pub group_name: Option<String>,
    /// The member revision the composer showed (decimal `u64`); group sends only.
    #[serde(default)]
    pub expected_member_revision: Option<String>,
    /// Set only by "Create it again" after an unknown create outcome.
    #[serde(default)]
    pub group_create_confirm_duplicate: Option<bool>,
    /// Local `MessageId` of the message this draft replies to; parsed by `draft_reply_target`.
    #[serde(default)]
    pub reply_to: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardDraftInput {
    pub id: String,
    pub conversation_id: String,
    pub expected_revision: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginComposeIntentInput {
    pub conversation_id: String,
    pub recipient_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndComposeIntentInput {
    pub id: String,
    pub conversation_id: String,
    pub expected_revision: String,
    #[serde(default)]
    pub return_to_conversation_id: Option<String>,
}

pub enum ComposeError {
    Ui {
        code: &'static str,
        message: String,
    },
    Core(CoreError),
    AfterRoute {
        source: CoreError,
        current_revision: u64,
    },
}

fn ui(code: &'static str, message: &'static str) -> ComposeError {
    ComposeError::Ui {
        code,
        message: message.to_owned(),
    }
}

/// Parses the optional reply target. A malformed ID is an ordinary invalid request.
pub fn draft_reply_target(input: &DraftInput) -> Result<Option<MessageId>, ComposeError> {
    input
        .reply_to
        .as_deref()
        .map(|value| {
            MessageId::from_str(value)
                .map_err(|_| ComposeError::Core(CoreError::InvalidRequest("reply target id")))
        })
        .transpose()
}

/// Whether core refused a draft send because its reply target is missing or in another conversation.
pub fn is_reply_target_refusal(error: &CoreError) -> bool {
    matches!(error, CoreError::InvalidRequest("reply target"))
}

/// The composer refusal for a reply target that is no longer usable. The draft is kept.
pub fn reply_target_unavailable() -> ComposeError {
    ui(
        "reply-unavailable",
        "The message you're replying to is no longer available.",
    )
}
fn revision(value: &str) -> Result<u64, ComposeError> {
    value
        .parse()
        .map_err(|_| ui("invalid-draft", "The draft revision is invalid."))
}

/// Accepts international (`+CC…`) and national numbers and short codes; separators are removed.
pub fn normalize_recipient(value: &str) -> Result<String, ComposeError> {
    let compact: String = value
        .trim()
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '.'))
        .collect();
    let (plus, digits) = match compact.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, compact.as_str()),
    };
    if (3..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        Ok(if plus {
            format!("+{digits}")
        } else {
            digits.to_owned()
        })
    } else {
        Err(ui(
            "invalid-recipient",
            "Recipients must be phone numbers (international +CC format, national digits, or a short code). Other address types are not supported.",
        ))
    }
}
fn parse_route(gateway: &str, sim: &str) -> Result<GatewayRoute, ComposeError> {
    Ok(GatewayRoute::Carrier {
        gateway_device_id: DeviceId::from_str(gateway)
            .map_err(|_| ui("invalid-route", "The phone ID is invalid."))?,
        subscription_id: sim.to_owned(),
    })
}
/// The single send admission guard for compose, quick reply and RCS. The setup flag wins over the
/// displayed availability, so a setting-up phone stays refused while its presence is delayed.
pub(crate) fn gateway_sendable(gateway: &GatewayView) -> Result<(), ComposeError> {
    if gateway.setting_up {
        return Err(ui(
            "gateway-setting-up",
            "The selected phone is still setting up; the draft was kept.",
        ));
    }
    let (code, message) = match gateway.availability {
        GatewayAvailability::Offline => (
            "gateway-offline",
            "The selected phone is offline; the draft was kept.",
        ),
        GatewayAvailability::NeverConnected => (
            "gateway-not-connected",
            "The selected phone has not connected yet; the draft was kept.",
        ),
        GatewayAvailability::SettingUp => (
            "gateway-setting-up",
            "The selected phone is still setting up; the draft was kept.",
        ),
        GatewayAvailability::NoSmsSim => (
            "gateway-no-sms-sim",
            "The selected phone has no SMS SIM; the draft was kept.",
        ),
        GatewayAvailability::SmsPermissionNeeded => (
            "gateway-permission-needed",
            "The selected phone needs SMS permission; the draft was kept.",
        ),
        GatewayAvailability::SmsUnavailable | GatewayAvailability::UnsupportedPlatform => (
            "gateway-unsupported",
            "The selected phone/SIM cannot send SMS; the draft was kept.",
        ),
        GatewayAvailability::CapabilitiesUnknown => (
            "gateway-capabilities-unknown",
            "The selected phone has not reported valid SMS capabilities; the draft was kept.",
        ),
        GatewayAvailability::Unknown
        | GatewayAvailability::Connected
        | GatewayAvailability::Delayed => {
            return Ok(());
        }
    };
    Err(ui(code, message))
}
fn other_party(message: &Message) -> Vec<String> {
    match message.payload.direction {
        Direction::Incoming => message.payload.sender_address.clone().into_iter().collect(),
        Direction::Outgoing => message.payload.recipients.clone(),
    }
}
fn conversation_context(
    client: &Client,
    conversation: ConversationId,
) -> Result<(Vec<String>, Option<Transport>), ComposeError> {
    let Some(latest) = client
        .latest_message(conversation)
        .map_err(ComposeError::Core)?
    else {
        return Ok((Vec::new(), None));
    };
    let mut transport = latest.payload.transport;
    if transport == Transport::Mms && latest.payload.direction == Direction::Outgoing {
        for index in 0..latest.payload.record.attachments.len() {
            if client
                .rcs_media_outgoing_status(latest.payload.record.message_id, index as u32)
                .map_err(ComposeError::Core)?
                .is_some()
            {
                transport = Transport::Rcs;
                break;
            }
        }
    }
    if transport == Transport::Mms {
        let context = client
            .mms_reply_context(conversation)
            .map_err(ComposeError::Core)?;
        return Ok((context.recipients, Some(transport)));
    }
    Ok((other_party(&latest), Some(transport)))
}
fn check_attachments(client: &Client, ids: &[String]) -> Result<Vec<AttachmentId>, ComposeError> {
    if ids.len() > MAX_ATTACHMENTS {
        return Err(ui(
            "invalid-attachment",
            "A message can carry at most 10 attachments.",
        ));
    }
    ids.iter()
        .map(|id| {
            let id = AttachmentId::from_str(id)
                .map_err(|_| ui("invalid-attachment", "The attachment ID is invalid."))?;
            let info = client.attachment_info(id).map_err(ComposeError::Core)?;
            if !info.state.is_local() {
                return Err(ui(
                    "invalid-attachment",
                    "Only attachments added on this device can be sent.",
                ));
            }
            Ok(id)
        })
        .collect()
}

pub fn save_draft(client: &Client, input: &DraftInput) -> Result<DraftView, ComposeError> {
    let expected = revision(&input.expected_revision)?;
    let is_new = DraftId::from_str(&input.id).is_err();
    let recipients = input
        .recipient_ids
        .iter()
        .map(|value| normalize_recipient(value))
        .collect::<Result<Vec<_>, _>>()?;
    let attachment_ids = check_attachments(client, &input.attachment_ids)?;
    let requested_route = match (
        input.gateway_id.as_deref().unwrap_or(""),
        input.sim_id.as_deref().unwrap_or(""),
    ) {
        ("", "") => None,
        (gateway, sim) if !gateway.is_empty() && !sim.is_empty() => {
            Some(parse_route(gateway, sim)?)
        }
        _ => return Err(ui("invalid-route", "Select a phone and SIM together.")),
    };
    let group_name = draft_group_name(&input.group_name, recipients.len())?;
    let update = ComposeDraftUpdate {
        group_name,
        text: input.text.clone(),
        recipients,
        attachment_ids,
        route: requested_route,
    };
    if is_new && input.conversation_id.is_empty() {
        if expected != 0 {
            return Err(ui(
                "invalid-draft",
                "A new draft must start at revision zero.",
            ));
        }
        return client
            .save_new_compose_draft(update)
            .map(|draft| draft_view(&draft))
            .map_err(ComposeError::Core);
    }
    let draft_id = match DraftId::from_str(&input.id) {
        Ok(id) => id,
        Err(_) => {
            let conversation = ConversationId::from_str(&input.conversation_id)
                .map_err(|_| ui("invalid-draft", "The conversation ID is invalid."))?;
            client
                .create_compose_draft(Some(conversation))
                .map_err(ComposeError::Core)?
                .draft_id
        }
    };
    let current = validate_draft_source(client, draft_id, &input.conversation_id)?;
    let route = update
        .route
        .clone()
        .or_else(|| current.as_ref().and_then(|draft| draft.route.clone()));
    let Some(current) = current else {
        // Let core report a redirect as `draft-moved` instead of masking it as not-found.
        return client
            .save_compose_draft(
                draft_id,
                expected,
                ComposeDraftUpdate {
                    group_name: update.group_name,
                    text: update.text,
                    recipients: update.recipients,
                    attachment_ids: update.attachment_ids,
                    route,
                },
            )
            .map(|draft| draft_view(&draft))
            .map_err(ComposeError::Core);
    };
    if !input.conversation_id.is_empty()
        && input.conversation_id != current.conversation_id.to_string()
    {
        return Err(ui(
            "invalid-draft",
            "The draft does not belong to this conversation.",
        ));
    }
    let saved = client
        .save_compose_draft(
            draft_id,
            expected,
            ComposeDraftUpdate {
                group_name: update.group_name,
                text: update.text,
                recipients: update.recipients,
                attachment_ids: update.attachment_ids,
                route,
            },
        )
        .map_err(ComposeError::Core)?;
    Ok(draft_view(&saved))
}

/// Longest group name a draft keeps, in Unicode code points (the composer's field limit).
const GROUP_NAME_MAX_CHARS: usize = 100;

/// The group name a draft keeps. Only a draft to two or more members has one; an empty or
/// blank name is no name.
fn draft_group_name(
    name: &Option<String>,
    recipient_count: usize,
) -> Result<Option<String>, ComposeError> {
    let Some(name) = name.as_deref().filter(|_| recipient_count > 1) else {
        return Ok(None);
    };
    if name.trim().is_empty() {
        return Ok(None);
    }
    if name.chars().count() > GROUP_NAME_MAX_CHARS {
        return Err(ui("invalid-draft", "The group name is too long."));
    }
    Ok(Some(name.to_owned()))
}

pub fn discard_draft(client: &Client, input: &DiscardDraftInput) -> Result<(), ComposeError> {
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| ui("invalid-draft", "The draft ID is invalid."))?;
    let conversation = ConversationId::from_str(&input.conversation_id)
        .map_err(|_| ui("invalid-draft", "The conversation ID is invalid."))?;
    let expected = revision(&input.expected_revision)?;
    if let Some(draft) = client.compose_draft(draft_id).map_err(ComposeError::Core)?
        && draft.conversation_id != conversation
    {
        return Err(ui(
            "invalid-draft",
            "The draft does not belong to this conversation.",
        ));
    }
    client
        .discard_compose_draft(draft_id, expected)
        .map_err(ComposeError::Core)
}

pub fn begin_compose_intent(
    client: &Client,
    input: &BeginComposeIntentInput,
) -> Result<DraftView, ComposeError> {
    let conversation = ConversationId::from_str(&input.conversation_id)
        .map_err(|_| ui("invalid-draft", "The conversation ID is invalid."))?;
    let recipients = input
        .recipient_ids
        .iter()
        .map(|value| normalize_recipient(value))
        .collect::<Result<Vec<_>, _>>()?;
    client
        .begin_compose_intent(conversation, recipients)
        .map(|draft| draft_view(&draft))
        .map_err(ComposeError::Core)
}

pub fn end_compose_intent(
    client: &Client,
    input: &EndComposeIntentInput,
) -> Result<DraftView, ComposeError> {
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| ui("invalid-draft", "The draft ID is invalid."))?;
    let conversation = ConversationId::from_str(&input.conversation_id)
        .map_err(|_| ui("invalid-draft", "The conversation ID is invalid."))?;
    let expected = revision(&input.expected_revision)?;
    let return_to = input
        .return_to_conversation_id
        .as_deref()
        .map(|id| {
            ConversationId::from_str(id)
                .map_err(|_| ui("invalid-draft", "The conversation ID is invalid."))
        })
        .transpose()?;
    validate_draft_source(client, draft_id, &conversation.to_string())?;
    client
        .end_compose_intent(draft_id, expected, return_to)
        .map(|draft| draft_view(&draft))
        .map_err(ComposeError::Core)
}

pub fn send_draft(
    client: &Client,
    input: &DraftInput,
    gateways: Option<&[GatewayView]>,
) -> Result<SendResultView, ComposeError> {
    let prepared = match prepare_draft_send(client, input, gateways)? {
        PreparedDraftSend::Ready(prepared) => prepared,
        PreparedDraftSend::Refused(view) => return Ok(view),
    };
    queue_prepared_draft_send(client, &prepared, gateways)
}

pub enum PreparedDraftSend {
    Ready(DraftInput),
    Refused(SendResultView),
}

/// Input of the explicit "Send again" command: the original message and the route to copy it to.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAgainInput {
    pub message_id: String,
    pub gateway_id: String,
    pub sim_id: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAgainResultView {
    /// The new message: an ordinary message with its own id. The link to the original is recorded
    /// on this device only.
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

/// Core refusals that mean the chosen carrier route cannot take this copy.
const ROUTE_REFUSALS: [&str; 3] = [
    "carrier route required",
    "subscription id",
    "MMS requires 1..=20 recipients",
];

/// Creates the explicit copy of a message that may not have reached the carrier. The message must
/// currently offer Send again for `revoked_devices`, which the host verified from its roster; the
/// route must pass the same guard a draft send passes.
pub fn send_again(
    client: &Client,
    input: &SendAgainInput,
    gateways: Option<&[GatewayView]>,
    revoked_devices: &HashSet<String>,
) -> Result<SendAgainResultView, ComposeError> {
    let original = MessageId::from_str(&input.message_id)
        .map_err(|_| ComposeError::Core(CoreError::SendAgainNotAllowed))?;
    let message = client
        .message_by_id(original)
        .map_err(ComposeError::Core)?
        .ok_or(ComposeError::Core(CoreError::SendAgainNotAllowed))?;
    let recovery =
        send_recovery_view(client, &message, revoked_devices).map_err(ComposeError::Core)?;
    // A repeat on the device that already made the copy is `already-sent-again`, not a refusal.
    if recovery
        .as_ref()
        .is_some_and(|view| view.sent_again.is_some())
    {
        return Err(ComposeError::Core(CoreError::AlreadySentAgain));
    }
    let Some(recovery) = recovery.filter(|view| view.can_send_again) else {
        return Err(ComposeError::Core(CoreError::SendAgainNotAllowed));
    };
    // A "not sent" message may go back through its own phone, which is ready again. A removed
    // phone is revoked, so it is never a route; any revoked gateway is refused by the lookup.
    let own_phone_allowed = recovery.kind == SendRecoveryKind::NotSent;
    let gateway = gateways
        .and_then(|gateways| find_route(gateways, &input.gateway_id, &input.sim_id))
        .filter(|gateway| !revoked_devices.contains(&gateway.id))
        .filter(|gateway| {
            own_phone_allowed
                || message
                    .target_gateway_id
                    .is_none_or(|target| target.to_string() != gateway.id)
        })
        .ok_or_else(route_unavailable)?;
    if !gateway.supports_sms {
        return Err(route_unavailable());
    }
    gateway_sendable(gateway).map_err(|_| route_unavailable())?;
    if message.payload.transport == Transport::Mms {
        check_mms_route(client, &message, gateway)?;
    }
    let route = parse_route(&input.gateway_id, &input.sim_id).map_err(|_| route_unavailable())?;
    let queued = client
        .send_again(original, route)
        .map_err(send_again_error)?;
    let conversation_id = different_conversation(
        client,
        message.payload.record.conversation_id,
        queued.conversation_id,
    )?;
    Ok(SendAgainResultView {
        message_id: queued.message_id.to_string(),
        conversation_id,
    })
}

fn different_conversation(
    client: &Client,
    original: ConversationId,
    queued: ConversationId,
) -> Result<Option<String>, ComposeError> {
    let original = client
        .conversation_redirect(original)
        .map_err(ComposeError::Core)?
        .unwrap_or(original);
    let queued = client
        .conversation_redirect(queued)
        .map_err(ComposeError::Core)?
        .unwrap_or(queued);
    Ok((queued != original).then(|| queued.to_string()))
}

fn route_unavailable() -> ComposeError {
    ui(
        "route-unavailable",
        "That phone can't send right now. Choose another.",
    )
}

/// The MMS limits a draft send checks on the route, applied to the original's content.
fn check_mms_route(
    client: &Client,
    message: &Message,
    gateway: &GatewayView,
) -> Result<(), ComposeError> {
    if !gateway.supports_mms
        || gateway.mms_content_version.unwrap_or(0) < 2
        || message.payload.recipients.len() > gateway.mms_max_recipients.unwrap_or(MAX_RECIPIENTS)
    {
        return Err(route_unavailable());
    }
    let images = message
        .payload
        .record
        .attachments
        .iter()
        .map(|reference| {
            client
                .attachment_info(reference.attachment_id)
                .map(|info| MmsImage {
                    id: info.attachment_id.to_string(),
                    bytes: info.plaintext_bytes,
                    media_type: info.media_type,
                })
                .map_err(ComposeError::Core)
        })
        .collect::<Result<Vec<_>, _>>()?;
    plan_mms(
        gateway.mms_max_bytes.unwrap_or(FALLBACK_MMS_MAX_BYTES),
        gateway.mms_content_version.unwrap_or(0),
        &message.payload.body,
        &images,
    )
    .map(|_| ())
    .map_err(|_| route_unavailable())
}

/// Maps a core refusal of a copy: route refusals become `route-unavailable`; the rest keep the
/// core's own code (`already-sent-again`, `attachments-unavailable`, `invalid-request`).
pub(crate) fn send_again_error(error: CoreError) -> ComposeError {
    match error {
        CoreError::InvalidRequest(reason) if ROUTE_REFUSALS.contains(&reason) => {
            route_unavailable()
        }
        other => ComposeError::Core(other),
    }
}

/// Consumes the durable intent accepted by the draft-sync service without rerunning gateway policy.
/// Hosts must only call this after that acceptance.
pub fn send_draft_accepted(
    client: &Client,
    input: &DraftInput,
    command_id: CommandId,
) -> Result<SendResultView, ComposeError> {
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| ui("invalid-draft", "Save the draft before sending it."))?;
    let revision = revision(&input.expected_revision)?;
    let parts = client
        .draft_send_intent_parts_count(draft_id, command_id)
        .map_err(ComposeError::Core)?
        .filter(|count| *count > 1);
    client
        .send_compose_draft_accepted_with_parts(draft_id, revision, command_id, None)
        .map_err(|source| ComposeError::AfterRoute {
            source,
            current_revision: revision,
        })?;
    let queued_conv = client
        .command_conversation_id(command_id)
        .map_err(ComposeError::Core)?;
    let input_conv = ConversationId::from_str(&input.conversation_id).ok();
    let conversation_id = match (input_conv, queued_conv) {
        (Some(original), Some(queued)) => different_conversation(client, original, queued)?,
        _ => None,
    };
    Ok(SendResultView {
        accepted: true,
        conversation_id,
        status: "queued-local",
        reason: None,
        revision: Some((revision + 1).to_string()),
        parts,
        group: None,
        refused_attachment_ids: None,
    })
}

fn invalid_group_recipients() -> ComposeError {
    ui(
        "invalid-recipient",
        "The recipients are not valid for sending.",
    )
}

/// Route, draft identity, and gateway list a send is checked against. Borrowed from the caller so
/// nothing is copied before validation passes.
struct SendRoute<'a> {
    draft_id: DraftId,
    expected: u64,
    gateways: &'a [GatewayView],
    gateway_id: &'a str,
    sim_id: &'a str,
    gateway: &'a GatewayView,
}

/// Validates a stored draft and persists route/recipient fields before a host creates a remote
/// send intent. A ready input must be used for both intent creation and acceptance.
pub fn prepare_draft_send(
    client: &Client,
    input: &DraftInput,
    gateways: Option<&[GatewayView]>,
) -> Result<PreparedDraftSend, ComposeError> {
    let SendRoute {
        draft_id,
        expected,
        gateways,
        gateway_id,
        sim_id,
        gateway,
    } = check_send_route(client, input, gateways)?;
    let stored = resolve_send_draft(client, input, draft_id, expected)?;
    let route = parse_route(gateway_id, sim_id)?;
    let implicit_reply = !client
        .compose_draft_is_new(draft_id)
        .map_err(ComposeError::Core)?;
    let group = client
        .group_view(stored.conversation_id)
        .map_err(ComposeError::Core)?;
    let mapped_group = group
        .as_ref()
        .is_some_and(|group| is_group_route_live(group.state));
    let route_gateway = match &route {
        GatewayRoute::Carrier {
            gateway_device_id, ..
        }
        | GatewayRoute::RcsLink { gateway_device_id } => *gateway_device_id,
    };
    let member_revision = input
        .expected_member_revision
        .as_deref()
        .map(revision)
        .transpose()?;
    let roster = group.as_ref().filter(|group| {
        mapped_group && implicit_reply && member_revision == Some(group.member_revision)
    });
    let linked = check_linked_group(
        client,
        stored.conversation_id,
        roster.map_or(&stored.recipients, |group| &group.members),
        implicit_reply,
        member_revision,
        route_gateway,
    )?;
    if let Some(check) = &linked
        && let Some(refusal) = linked_group_refusal(check, gateways, expected, implicit_reply)?
    {
        return Ok(PreparedDraftSend::Refused(refusal));
    }
    let (derived_recipients, latest_transport) =
        conversation_context(client, stored.conversation_id)?;
    let recipients = if let Some(group) = roster {
        group.members.clone()
    } else if !stored.recipients.is_empty() {
        stored.recipients.clone()
    } else {
        derived_recipients
    };
    if linked.is_some()
        && roster.is_none()
        && stored.recipients.is_empty()
        && let Some(check) = check_linked_group(
            client,
            stored.conversation_id,
            &recipients,
            false,
            member_revision,
            route_gateway,
        )?
        && check.refusal == Some(LinkedGroupRefusal::MembersChanged)
    {
        return Ok(PreparedDraftSend::Refused(members_changed_refusal(
            expected,
            Some(checked_group(&check)),
        )));
    }
    check_send_content(&stored, &recipients)?;
    let attachment_ids: Vec<String> = stored
        .attachment_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let attachment_info = load_attachment_infos(client, &attachment_ids)?;
    check_attachments(client, &attachment_ids)?;
    let rcs_media_route = !attachment_info.is_empty()
        && rcs_media_route_for_conversation(
            client,
            stored.conversation_id,
            &recipients,
            latest_transport,
            group.as_ref(),
            &route,
            input.group_create_confirm_duplicate.unwrap_or(false),
        )?;
    let requires_mms = !rcs_media_route
        && compose_transport(&recipients, &stored.text, !attachment_info.is_empty())
            == Transport::Mms;
    if requires_mms {
        check_mms_capacity(gateway, recipients.len(), &stored.text, &attachment_info)?;
    }
    let (draft_id, revision) =
        persist_send_route(client, draft_id, expected, &stored, &recipients, route)?;
    // A route/recipient update can move a draft. Re-resolve immediately before intent creation.
    client
        .resolve_compose_draft_for_send(draft_id, revision)
        .map_err(ComposeError::Core)?;
    Ok(PreparedDraftSend::Ready(DraftInput {
        id: draft_id.to_string(),
        conversation_id: stored.conversation_id.to_string(),
        text: stored.text,
        recipient_ids: recipients,
        attachment_ids,
        gateway_id: Some(gateway_id.to_owned()),
        sim_id: Some(sim_id.to_owned()),
        expected_revision: revision.to_string(),
        group_name: input.group_name.clone(),
        expected_member_revision: input.expected_member_revision.clone(),
        group_create_confirm_duplicate: input.group_create_confirm_duplicate,
        reply_to: input.reply_to.clone(),
    }))
}

/// Checks the draft id, reply target, and selected phone/SIM before any server state is read.
fn check_send_route<'a>(
    client: &Client,
    input: &'a DraftInput,
    gateways: Option<&'a [GatewayView]>,
) -> Result<SendRoute<'a>, ComposeError> {
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| ui("invalid-draft", "Save the draft before sending it."))?;
    let expected = revision(&input.expected_revision)?;
    draft_reply_target(input)?;
    let (gateway_id, sim_id) = match (input.gateway_id.as_deref(), input.sim_id.as_deref()) {
        (Some(gateway), Some(sim)) if !gateway.is_empty() && !sim.is_empty() => (gateway, sim),
        _ => {
            return Err(ui(
                "invalid-route",
                "Select a phone and SIM before sending.",
            ));
        }
    };
    let gateways = gateways.ok_or_else(|| {
        ui(
            "gateways-unknown",
            "Phone capabilities have not been loaded from the server yet; the draft was kept.",
        )
    })?;
    let gateway = find_route(gateways, gateway_id, sim_id).ok_or_else(|| {
        ui(
            "gateway-unavailable",
            "The selected phone/SIM is not currently reported by the server; the draft was kept.",
        )
    })?;
    if !gateway.supports_sms {
        return Err(ui(
            "gateway-unsupported",
            "The selected phone/SIM cannot send SMS; the draft was kept.",
        ));
    }
    gateway_sendable(gateway)?;
    validate_draft_source(client, draft_id, &input.conversation_id)?;
    Ok(SendRoute {
        draft_id,
        expected,
        gateways,
        gateway_id,
        sim_id,
        gateway,
    })
}

/// Reads the stored draft for sending. A draft that belongs to another conversation, or that has
/// moved past the revision the caller saw, is refused.
fn resolve_send_draft(
    client: &Client,
    input: &DraftInput,
    draft_id: DraftId,
    expected: u64,
) -> Result<ComposeDraft, ComposeError> {
    let stored: ComposeDraft = client
        .resolve_compose_draft_for_send(draft_id, expected)
        .map_err(ComposeError::Core)?;
    if !input.conversation_id.is_empty()
        && input.conversation_id != stored.conversation_id.to_string()
    {
        return Err(ui(
            "invalid-draft",
            "The draft does not belong to this conversation.",
        ));
    }
    if stored.revision != expected {
        return Err(ComposeError::Core(CoreError::StaleDraft {
            current_revision: stored.revision,
        }));
    }
    Ok(stored)
}

/// Asks the client whether a group send is linked to the phone it is routed through.
fn check_linked_group(
    client: &Client,
    conversation_id: ConversationId,
    recipients: &[String],
    implicit_reply: bool,
    expected_member_revision: Option<u64>,
    route_gateway: DeviceId,
) -> Result<Option<LinkedGroupSendCheck>, ComposeError> {
    client
        .check_linked_group_send(
            conversation_id,
            recipients,
            implicit_reply,
            expected_member_revision,
            route_gateway,
        )
        .map_err(|error| match error {
            CoreError::InvalidRequest(_) => invalid_group_recipients(),
            other => ComposeError::Core(other),
        })
}

/// The refusal a linked group returns before the send is queued, or the error it raises.
fn linked_group_refusal(
    check: &LinkedGroupSendCheck,
    gateways: &[GatewayView],
    expected: u64,
    implicit_reply: bool,
) -> Result<Option<SendResultView>, ComposeError> {
    match check.refusal {
        Some(LinkedGroupRefusal::Withdrawn) => Ok(Some(refused_before_submit(
            expected,
            SendRefusalReason::Withdrawn,
            None,
        ))),
        Some(LinkedGroupRefusal::NotLinkOwner) => {
            let message = check
                .group
                .owner_device_id
                .and_then(|owner| {
                    gateways
                        .iter()
                        .find(|gateway| gateway.id == owner.to_string())
                })
                .filter(|owner| !owner.name.trim().is_empty())
                .map(|owner| format!("choose {} to message this group.", owner.name))
                .unwrap_or_else(|| "the phone linked to this group isn't available.".to_owned());
            Err(ComposeError::Ui {
                code: "group-route-not-owner",
                message,
            })
        }
        Some(LinkedGroupRefusal::MembersChanged) if !implicit_reply => {
            Err(invalid_group_recipients())
        }
        Some(LinkedGroupRefusal::MembersChanged) => Ok(Some(members_changed_refusal(
            expected,
            Some(checked_group(check)),
        ))),
        None => Ok(None),
    }
}

/// The members a refused group send was checked against, so the composer can show them.
fn checked_group(check: &LinkedGroupSendCheck) -> GroupRefusalView {
    GroupRefusalView {
        members: check.group.members.clone(),
        member_revision: check.group.member_revision.to_string(),
    }
}

/// Refuses a send with no recipients, no content, or recipients that cannot be sent to.
fn check_send_content(stored: &ComposeDraft, recipients: &[String]) -> Result<(), ComposeError> {
    if recipients.is_empty() {
        return Err(ui(
            "invalid-recipient",
            "Add a recipient before sending; the draft was kept.",
        ));
    }
    if stored.text.trim().is_empty() && stored.attachment_ids.is_empty() {
        return Err(ui(
            "empty-message",
            "Write a message or add an attachment before sending.",
        ));
    }
    if stored.text.len() > MAX_BODY_BYTES {
        return Err(ui("message-too-long", "The message is too long to send."));
    }
    if recipients.len() > MAX_RECIPIENTS || recipients.iter().any(|r| r.is_empty() || r.len() > 256)
    {
        return Err(ui(
            "invalid-recipient",
            "The recipients are not valid for sending.",
        ));
    }
    Ok(())
}

fn load_attachment_infos(
    client: &Client,
    attachment_ids: &[String],
) -> Result<Vec<AttachmentInfo>, ComposeError> {
    attachment_ids
        .iter()
        .map(|id| {
            AttachmentId::from_str(id)
                .map_err(|_| ui("invalid-attachment", "The attachment ID is invalid."))
                .and_then(|id| client.attachment_info(id).map_err(ComposeError::Core))
        })
        .collect()
}

/// Checks that the selected MMS route can carry this send: MMS capability, recipient limit, and
/// whether the content fits the route's size limit after image resizing.
fn check_mms_capacity(
    gateway: &GatewayView,
    recipient_count: usize,
    text: &str,
    attachments: &[AttachmentInfo],
) -> Result<(), ComposeError> {
    if !gateway.supports_mms || gateway.mms_content_version.unwrap_or(0) < 2 {
        return Err(ui(
            "mms-unsupported",
            "The selected phone/SIM does not report MMS capability version 2; the draft was kept.",
        ));
    }
    if recipient_count > gateway.mms_max_recipients.unwrap_or(MAX_RECIPIENTS) {
        return Err(ui(
            "mms-too-many-recipients",
            "This MMS phone route does not support that many recipients; the draft was kept.",
        ));
    }
    let images = attachments
        .iter()
        .map(|info| MmsImage {
            id: info.attachment_id.to_string(),
            bytes: info.plaintext_bytes,
            media_type: info.media_type.clone(),
        })
        .collect::<Vec<_>>();
    let Err(error) = plan_mms(
        gateway.mms_max_bytes.unwrap_or(FALLBACK_MMS_MAX_BYTES),
        gateway.mms_content_version.unwrap_or(0),
        text,
        &images,
    ) else {
        return Ok(());
    };
    let message = match error {
        MmsPlanError::TooLarge => {
            "The MMS content already exceeds this route's size limit; the draft was kept."
                .to_owned()
        }
        MmsPlanError::NonResizableImageTooLarge { image_id } => attachments
            .iter()
            .find(|info| info.attachment_id.to_string() == image_id)
            .map(|info| format!("{} cannot be resized to fit this route's MMS size limit; the draft was kept.", info.display_name))
            .unwrap_or_else(|| "An attachment cannot be resized to fit this route's MMS size limit; the draft was kept.".to_owned()),
    };
    Err(ComposeError::Ui {
        code: "mms-too-large",
        message,
    })
}

/// Saves the route and recipients when either differs from the stored draft, and returns the
/// draft identity and revision to send. A save that moved the draft is refused.
fn persist_send_route(
    client: &Client,
    draft_id: DraftId,
    expected: u64,
    stored: &ComposeDraft,
    recipients: &[String],
    route: GatewayRoute,
) -> Result<(DraftId, u64), ComposeError> {
    if stored.route.as_ref() == Some(&route) && recipients == stored.recipients.as_slice() {
        return Ok((draft_id, expected));
    }
    let saved = client
        .save_compose_draft(
            draft_id,
            expected,
            ComposeDraftUpdate {
                group_name: draft_group_name(&stored.group_name, recipients.len())?,
                text: stored.text.clone(),
                recipients: recipients.to_vec(),
                attachment_ids: stored.attachment_ids.clone(),
                route: Some(route),
            },
        )
        .map_err(ComposeError::Core)?;
    if saved.draft_id != draft_id || saved.conversation_id != stored.conversation_id {
        return Err(ComposeError::Core(CoreError::DraftMoved {
            draft_id: saved.draft_id,
            conversation_id: saved.conversation_id,
            current_revision: saved.revision,
        }));
    }
    Ok((saved.draft_id, saved.revision))
}

fn queue_prepared_draft_send(
    client: &Client,
    input: &DraftInput,
    gateways: Option<&[GatewayView]>,
) -> Result<SendResultView, ComposeError> {
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| ui("invalid-draft", "Save the draft before sending it."))?;
    let revision = revision(&input.expected_revision)?;
    let stored = client
        .resolve_compose_draft_for_send(draft_id, revision)
        .map_err(ComposeError::Core)?;
    let reply_to = draft_reply_target(input)?;
    let parts = prepared_draft_send_parts(client, input, gateways)?;
    let transport = compose_transport(
        &stored.recipients,
        &stored.text,
        !stored.attachment_ids.is_empty(),
    );
    let group = match parts.as_ref() {
        None if stored.recipients.len() > 1 => Some(group_send(input)?),
        _ => None,
    };
    // A split MMS send is always checked as MMS; any other send is checked against its transport.
    let expected_transport = if parts.is_some() {
        Transport::Mms
    } else {
        transport
    };
    let parts_count = parts
        .as_ref()
        .map(|parts| (parts.image_groups.len() + usize::from(parts.caption)) as u32);
    let options = ComposeSendOptions {
        expected_transport: Some(expected_transport),
        group,
        parts,
        reply_to,
    };
    let sent = client.send_compose_draft_with_options(draft_id, revision, options);
    if matches!(sent, Err(CoreError::GroupMembersChanged)) {
        let group =
            group_refusal_view(client, stored.conversation_id).map_err(ComposeError::Core)?;
        return Ok(members_changed_refusal(revision, group));
    }
    if let Err(source) = &sent
        && is_reply_target_refusal(source)
    {
        return Err(reply_target_unavailable());
    }
    let queued = match sent {
        Ok(queued) => queued,
        Err(source) => {
            let current_revision = match &source {
                CoreError::DraftMoved {
                    current_revision, ..
                } => *current_revision,
                _ => client
                    .compose_draft(draft_id)
                    .ok()
                    .flatten()
                    .map(|draft| draft.revision)
                    .unwrap_or(revision),
            };
            return Err(ComposeError::AfterRoute {
                source,
                current_revision,
            });
        }
    };
    let conversation_id =
        different_conversation(client, stored.conversation_id, queued.conversation_id)?;
    Ok(SendResultView {
        accepted: true,
        conversation_id,
        status: "queued-local",
        reason: None,
        revision: Some((revision + 1).to_string()),
        parts: parts_count,
        group: None,
        refused_attachment_ids: None,
    })
}

/// Whether a group's RCS route is active, including while proof is pending.
fn has_active_group_link(
    client: &Client,
    conversation_id: ConversationId,
) -> Result<bool, ComposeError> {
    Ok(client
        .linked_group(conversation_id)
        .map_err(ComposeError::Core)?
        .is_some_and(|view| is_active_group_link(view.state)))
}

fn is_group_route_live(state: GroupLinkState) -> bool {
    matches!(state, GroupLinkState::Live | GroupLinkState::Paused)
}

fn is_active_group_link(state: GroupLinkState) -> bool {
    is_group_route_live(state) || state == GroupLinkState::Proving
}

fn rcs_media_route_for_conversation(
    client: &Client,
    conversation: ConversationId,
    recipients: &[String],
    latest_transport: Option<Transport>,
    group: Option<&peppy_client_core::GroupView>,
    route: &GatewayRoute,
    confirm_duplicate: bool,
) -> Result<bool, ComposeError> {
    if latest_transport == Some(Transport::Rcs)
        || group.is_some_and(|group| is_active_group_link(group.state))
    {
        return Ok(true);
    }
    let route_gateway = match route {
        GatewayRoute::Carrier {
            gateway_device_id, ..
        }
        | GatewayRoute::RcsLink { gateway_device_id } => *gateway_device_id,
    };
    if group.is_none() && recipients.len() == 1 {
        let target = client
            .resolve_send_conversation_for_route(conversation, recipients, route)
            .map_err(ComposeError::Core)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        if target != conversation
            && (conversation_context(client, target)?.1 == Some(Transport::Rcs)
                || matches!(client.rcs_eligibility_projection(target, route_gateway, now)
                .map_err(ComposeError::Core)?, Some(p) if p.eligibility == peppy_client_core::RcsEligibility::Eligible))
        {
            return Ok(true);
        }
    }
    group_creation_media_route(
        client,
        group,
        route_gateway,
        recipients.len(),
        confirm_duplicate,
    )
}

/// Advisory compose policy only. The gateway still owns the one-use create and send permits.
fn group_creation_media_route(
    client: &Client,
    group: Option<&peppy_client_core::GroupView>,
    gateway: DeviceId,
    recipient_count: usize,
    confirm_duplicate: bool,
) -> Result<bool, ComposeError> {
    if recipient_count < 2 {
        return Ok(false);
    }
    if group.is_some_and(|view| {
        !view.can_create && !(confirm_duplicate && view.create_needs_confirmation)
    }) {
        return Ok(false);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    client
        .rcs_gateway_supported(gateway, now)
        .map_err(ComposeError::Core)
}

/// Group fields of a draft send. The revision is the composer's expectation; core refuses a mismatch.
fn group_send(input: &DraftInput) -> Result<GroupDraftSend, ComposeError> {
    Ok(GroupDraftSend {
        group_name: input.group_name.clone(),
        expected_member_revision: input
            .expected_member_revision
            .as_deref()
            .map(revision)
            .transpose()?,
        group_create_confirm_duplicate: input.group_create_confirm_duplicate.unwrap_or(false),
    })
}

/// A group send refused before anything was queued: the draft is kept at `revision`, and the
/// refusal carries the members the send was checked against so the composer can show them.
fn members_changed_refusal(revision: u64, group: Option<GroupRefusalView>) -> SendResultView {
    refused_before_submit(revision, SendRefusalReason::MembersChanged, group)
}

/// A send refused before anything was queued, for `reason`, at the draft's `revision`.
fn refused_before_submit(
    revision: u64,
    reason: SendRefusalReason,
    group: Option<GroupRefusalView>,
) -> SendResultView {
    SendResultView {
        accepted: false,
        conversation_id: None,
        status: "failed-before-submit",
        reason: Some(reason.code().to_owned()),
        revision: Some(revision.to_string()),
        parts: None,
        group,
        refused_attachment_ids: None,
    }
}

/// The group fields to persist with a remote draft-send intent: present for a send to two or
/// more members, so the accepted send carries the same expectations as a local one.
pub fn prepared_draft_send_group(
    input: &DraftInput,
) -> Result<Option<GroupDraftSend>, ComposeError> {
    if input.recipient_ids.len() < 2 {
        return Ok(None);
    }
    group_send(input).map(Some)
}

/// Computes the immutable split plan to persist with a remote draft-send intent.
pub fn prepared_draft_send_parts(
    client: &Client,
    input: &DraftInput,
    gateways: Option<&[GatewayView]>,
) -> Result<Option<DraftSendParts>, ComposeError> {
    if input.attachment_ids.is_empty() {
        return Ok(None);
    }
    if let Ok(conversation) = ConversationId::from_str(&input.conversation_id) {
        let (_, transport) = conversation_context(client, conversation)?;
        if transport == Some(Transport::Rcs) || has_active_group_link(client, conversation)? {
            return Ok(None);
        }
    }
    let (Some(gateway_id), Some(sim_id), Some(gateways)) = (
        input.gateway_id.as_deref(),
        input.sim_id.as_deref(),
        gateways,
    ) else {
        return Ok(None);
    };
    let Some(gateway) = find_route(gateways, gateway_id, sim_id) else {
        return Ok(None);
    };
    if let Ok(conversation) = ConversationId::from_str(&input.conversation_id)
        && let Ok(route) = parse_route(gateway_id, sim_id)
    {
        let group = client
            .group_view(conversation)
            .map_err(ComposeError::Core)?;
        let (derived_recipients, latest_transport) = conversation_context(client, conversation)?;
        let recipients = if input.recipient_ids.is_empty() {
            derived_recipients
        } else {
            input.recipient_ids.clone()
        };
        if rcs_media_route_for_conversation(
            client,
            conversation,
            &recipients,
            latest_transport,
            group.as_ref(),
            &route,
            input.group_create_confirm_duplicate.unwrap_or(false),
        )? {
            return Ok(None);
        }
    }
    let images = input
        .attachment_ids
        .iter()
        .map(|id| {
            let id = AttachmentId::from_str(id)
                .map_err(|_| ui("invalid-attachment", "The attachment ID is invalid."))?;
            let info = client.attachment_info(id).map_err(ComposeError::Core)?;
            Ok(MmsImage {
                id: id.to_string(),
                bytes: info.plaintext_bytes,
                media_type: info.media_type,
            })
        })
        .collect::<Result<Vec<_>, ComposeError>>()?;
    let plan = plan_mms(
        gateway.mms_max_bytes.unwrap_or(FALLBACK_MMS_MAX_BYTES),
        gateway.mms_content_version.unwrap_or(0),
        &input.text,
        &images,
    )
    .map_err(|_| {
        ui(
            "mms-too-large",
            "The MMS content exceeds this route's size limit; the draft was kept.",
        )
    })?;
    let MmsPlan::Split {
        caption,
        image_groups,
    } = plan
    else {
        return Ok(None);
    };
    Ok(Some(DraftSendParts {
        caption,
        image_groups: image_groups
            .into_iter()
            .map(|group| {
                group
                    .into_iter()
                    .map(|id| {
                        AttachmentId::from_str(&id)
                            .map_err(|_| ComposeError::Core(CoreError::Database))
                    })
                    .collect()
            })
            .collect::<Result<_, _>>()?,
    }))
}

/// Ensures a draft's live or redirected source belongs to the caller before any operation that
/// could expose a moved target or persist a route.
fn validate_draft_source(
    client: &Client,
    draft_id: DraftId,
    conversation_id: &str,
) -> Result<Option<ComposeDraft>, ComposeError> {
    let current = client.compose_draft(draft_id).map_err(ComposeError::Core)?;
    if conversation_id.is_empty() {
        return Ok(current);
    }
    let source = current
        .as_ref()
        .map(|draft| draft.conversation_id)
        .or(client
            .compose_draft_source_conversation(draft_id)
            .map_err(ComposeError::Core)?);
    if source.is_some_and(|source| source.to_string() != conversation_id) {
        return Err(ui(
            "invalid-draft",
            "The draft does not belong to this conversation.",
        ));
    }
    Ok(current)
}

#[cfg(test)]
#[path = "compose_tests.rs"]
mod compose_tests;
