//! Bounded MCP tool catalogue and dispatcher.
//!
//! This module deliberately returns MCP result objects rather than JSON-RPC
//! envelopes; the public server owns protocol framing.
use std::{
    fs,
    io::{Cursor, Read},
    str::FromStr,
    sync::{Arc, LazyLock},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageReader, Limits};
use peppy_client_core::{
    AttachmentId, Client, ConversationId, Direction, GatewayRoute, McpCommand, MessageId, SendState,
};
use peppy_desktop_api::{GatewayAvailability, GatewayView};
use peppy_hosted_api::mcp::{
    MCP_TOOL_SCOPES, McpScope, McpWorkerCallRequest, mcp_scopes_allow, mcp_tool_scopes,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::Runtime;

const MAX_CONVERSATIONS: usize = 100;
const MAX_MESSAGES: usize = 100;
const MAX_ATTACHMENT_DESCRIPTORS: usize = 20;
const MAX_ROUTE_CHOICES: usize = 100;
const MAX_ATTACHMENT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 4096;
const MAX_IMAGE_DECODE_ALLOCATION: u64 = 64 * 1024 * 1024;
const MAX_TOOL_RESULT_BYTES: usize = 3 * 1024 * 1024;
static IMAGE_DECODE_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid tools/call request")]
    InvalidRequest,
    #[error("runtime identity does not match request")]
    IdentityMismatch,
    /// The host revoked this grant. Answered like a revoked device: forbidden.
    #[error("grant has been revoked")]
    Revoked,
}

/// Refusal for a new write under a revoked grant. Replays of an existing
/// receipt are answered before this check, so they stay allowed.
const REVOKED_GRANT: (&str, &str) = ("revoked_grant", "The grant has been revoked.");

pub fn list_tools(scopes: &[McpScope]) -> Value {
    let mut tools = Vec::new();
    for entry in MCP_TOOL_SCOPES {
        if mcp_scopes_allow(scopes, entry.required_scopes) {
            let tool = match entry.name {
                "list_conversations" => tool(
                    "list_conversations",
                    "List the vault's recent conversations.",
                    json!({"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":100}},"additionalProperties":false}),
                ),
                "get_messages" => tool(
                    "get_messages",
                    "Get a bounded chronological page of messages.",
                    json!({"type":"object","required":["conversation_id"],"properties":{"conversation_id":{"type":"string","format":"uuid"},"before":{"type":"string","format":"uuid"},"limit":{"type":"integer","minimum":1,"maximum":100}},"additionalProperties":false}),
                ),
                "get_attachment" => tool(
                    "get_attachment",
                    "Return a bounded local raster image as inline base64.",
                    json!({"type":"object","required":["attachment_id"],"properties":{"attachment_id":{"type":"string","format":"uuid"}},"additionalProperties":false}),
                ),
                "list_contacts" => tool(
                    "list_contacts",
                    "List sanitized contacts from a local contact book.",
                    json!({"type":"object","properties":{"book_id":{"type":"string"},"query":{"type":"string","maxLength":1024},"limit":{"type":"integer","minimum":1,"maximum":100}},"additionalProperties":false}),
                ),
                "send_message" => tool(
                    "send_message",
                    "Queue a text message; queued does not mean delivered.",
                    write_schema(false),
                ),
                "send_reaction_text" => tool(
                    "send_reaction_text",
                    "Queue literal reaction text as an ordinary message.",
                    write_schema(true),
                ),
                "send_image" => tool(
                    "send_image",
                    "Queue an inline PNG, JPEG, or WebP image (at most 2 MiB encoded, 4096 pixels per side, and 64 MiB decoded) as MMS; queued does not mean delivered.",
                    image_schema(),
                ),
                _ => continue,
            };
            tools.push(tool);
        }
    }
    json!({"tools": tools})
}

pub async fn call_tool(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
) -> Result<Value, ToolError> {
    if runtime.vault_id().0 != request.vault_id || runtime.device_id().0 != request.device_id {
        return Err(ToolError::IdentityMismatch);
    }
    let params = request
        .request
        .get("params")
        .ok_or(ToolError::InvalidRequest)?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or(ToolError::InvalidRequest)?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let required = required_scopes(name).ok_or(ToolError::InvalidRequest)?;
    if !mcp_scopes_allow(&request.scopes, required) {
        return Ok(error_result(
            "forbidden",
            "The grant does not permit this tool.",
        ));
    }
    let result = match name {
        "list_conversations" => list_conversations(runtime.client(), &arguments),
        "get_messages" => get_messages(runtime.client(), &arguments),
        "get_attachment" => get_attachment(runtime.client(), &arguments).await,
        "list_contacts" => list_contacts(runtime.client(), &arguments),
        "send_message" => send_message(runtime, request, &arguments).await,
        "send_image" => send_image(runtime, request, &arguments).await,
        "send_reaction_text" => send_reaction_text(runtime, request, &arguments).await,
        _ => Err(("unknown_tool", "Unknown tool.")),
    };
    if matches!(&result, Err((code, _)) if *code == REVOKED_GRANT.0) {
        return Err(ToolError::Revoked);
    }
    Ok(match result {
        Ok(value) if value.get("content").is_some() => value,
        Ok(value) => success(value),
        Err((code, message)) => error_result(code, message),
    })
}

fn required_scopes(name: &str) -> Option<&'static [McpScope]> {
    mcp_tool_scopes(name)
}

fn list_conversations(
    client: &Client,
    args: &Value,
) -> Result<Value, (&'static str, &'static str)> {
    let limit = bounded_limit(args, MAX_CONVERSATIONS)?;
    let conversations = client.list_conversations().map_err(core_error)?;
    Ok(
        json!({"conversations": conversations.into_iter().take(limit).map(|item| json!({"conversation_id":item.conversation_id,"unread_count":item.unread_count,"pinned":item.pinned,"folder":format!("{:?}", item.folder).to_lowercase()})).collect::<Vec<_>>() }),
    )
}

fn get_messages(client: &Client, args: &Value) -> Result<Value, (&'static str, &'static str)> {
    let conversation_id = id(args, "conversation_id")
        .map(ConversationId)
        .map_err(|_| ("invalid_arguments", "conversation_id must be a UUID."))?;
    let before = args
        .get("before")
        .map(|_| id(args, "before").map(MessageId))
        .transpose()
        .map_err(|_| ("invalid_arguments", "before must be a UUID."))?;
    let page = client
        .messages_page(conversation_id, before, bounded_limit(args, MAX_MESSAGES)?)
        .map_err(core_error)?;
    let page_has_more = page.has_more;
    let page_message_count = page.messages.len();
    let mut envelope_bytes = serialized_success_len(&json!({"messages":[],"has_more":false}));
    let mut newest_first = Vec::new();
    for message in page.messages.into_iter().rev() {
        let message = json!({"message_id":message.payload.record.message_id,"conversation_id":message.payload.record.conversation_id,"body":message.payload.body,"attachments":attachment_descriptors(client, message.payload.record.attachments.iter().map(|item| item.attachment_id)),"recipients":message.payload.recipients,"direction":match message.payload.direction { Direction::Incoming => "incoming", Direction::Outgoing => "outgoing" },"transport":format!("{:?}", message.payload.transport).to_lowercase(),"send_state":message.send_state.map(send_state_label)});
        let contribution = escaped_json_string_content_len(&message);
        let separator = usize::from(!newest_first.is_empty());
        if envelope_bytes + separator + contribution > MAX_TOOL_RESULT_BYTES {
            break;
        }
        envelope_bytes += separator + contribution;
        newest_first.push(message);
    }
    let has_more = page_has_more || newest_first.len() < page_message_count;
    newest_first.reverse();
    let messages = newest_first;
    Ok(json!({"messages":messages,"has_more":has_more}))
}

fn attachment_descriptors(client: &Client, ids: impl Iterator<Item = AttachmentId>) -> Vec<Value> {
    ids.take(MAX_ATTACHMENT_DESCRIPTORS).map(|id| {
        let info = client.attachment_info(id).ok();
        json!({"attachment_id":id,
            "mime":info.as_ref().map(|item| item.media_type.chars().take(256).collect::<String>()),
            "name":info.as_ref().map(|item| item.display_name.chars().take(256).collect::<String>()),
            "size":info.as_ref().map(|item| item.plaintext_bytes)})
    }).collect()
}

async fn get_attachment(
    client: &Client,
    args: &Value,
) -> Result<Value, (&'static str, &'static str)> {
    let attachment_id = id(args, "attachment_id")
        .map(AttachmentId)
        .map_err(|_| ("invalid_arguments", "attachment_id must be a UUID."))?;
    if client
        .attachment_info(attachment_id)
        .map_err(core_error)?
        .plaintext_bytes
        > MAX_ATTACHMENT_BYTES
    {
        return Err((
            "unsupported_attachment",
            "The attachment must be a valid bounded PNG, JPEG, or WebP.",
        ));
    }
    let file = client
        .open_native_plaintext(attachment_id)
        .map_err(core_error)?;
    let mut bytes = Vec::new();
    fs::File::open(file.path())
        .and_then(|file| file.take(MAX_ATTACHMENT_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| {
            (
                "attachment_unavailable",
                "The attachment is not locally available.",
            )
        })?;
    attachment_result(&bytes).await
}

async fn attachment_result(bytes: &[u8]) -> Result<Value, (&'static str, &'static str)> {
    let mime = validate_raster_image(bytes).await.map_err(|_| {
        (
            "unsupported_attachment",
            "The attachment must be a valid bounded PNG, JPEG, or WebP.",
        )
    })?;
    Ok(
        json!({"content":[{"type":"image","mimeType":mime,"data":STANDARD.encode(bytes)}],"isError":false}),
    )
}

fn list_contacts(client: &Client, args: &Value) -> Result<Value, (&'static str, &'static str)> {
    let book_id = optional_contact_string(args, "book_id")?;
    let query = optional_contact_string(args, "query")?.unwrap_or("");
    let Some(book_id) = book_id else {
        let raw = client.list_contact_books_json().map_err(core_error)?;
        let value: Value = serde_json::from_str(&raw)
            .map_err(|_| ("core_error", "Local contact data is unavailable."))?;
        return Ok(json!({"books":value.get("books").cloned().unwrap_or_else(|| json!([]))}));
    };
    if query.len() > 1024 {
        return Err(("invalid_arguments", "query is too long."));
    }
    let raw = client.contact_book_view(&json!({"schema_version":1,"book_id":book_id,"search":query,"limit":bounded_limit(args, 100)?,"offset":0}).to_string()).map_err(core_error)?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| ("core_error", "Local contact data is unavailable."))?;
    Ok(json!({"contacts":value.get("contacts").cloned().unwrap_or_else(|| json!([]))}))
}

fn optional_contact_string<'a>(
    args: &'a Value,
    name: &str,
) -> Result<Option<&'a str>, (&'static str, &'static str)> {
    args.get(name)
        .map(|value| {
            value
                .as_str()
                .ok_or(("invalid_arguments", "Contact arguments must be strings."))
        })
        .transpose()
}

async fn send_message(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
    args: &Value,
) -> Result<Value, (&'static str, &'static str)> {
    queue(
        runtime,
        request,
        args,
        "send_message",
        SendContent {
            recipients: recipients(args)?,
            body: text(args)?,
            attachment_ids: Vec::new(),
        },
    )
    .await
}
async fn send_image(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
    args: &Value,
) -> Result<Value, (&'static str, &'static str)> {
    let key = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .ok_or(("invalid_arguments", "idempotency_key is required."))?;
    let request_hash = canonical_request_hash("send_image", args)?;
    if let Some(replay) =
        lookup_idempotent_command(runtime, request, "send_image", key, &request_hash)?
    {
        return Ok(replay);
    }
    ensure_grant_writable(runtime, request).await?;
    let recipients = recipients(args)?;
    let conversation_id = conversation(args)?;
    let body = optional_text(args)?;
    validate_explicit_route(args)?;
    let image = args
        .get("image")
        .and_then(Value::as_str)
        .ok_or(("invalid_arguments", "image is required."))?;
    let bytes = decode_inline_image(image).await?;
    let path = runtime
        .state_dir()
        .join(format!("mcp-image-{}", Uuid::new_v4()));
    write_private_scratch(&path, &bytes)
        .map_err(|_| ("storage_unavailable", "Cannot prepare the image."))?;
    let prepared =
        runtime
            .client()
            .prepare_attachment(&path, raster_mime(&bytes).unwrap(), "mcp-image");
    let cleanup = fs::remove_file(&path);
    let prepared = match prepared {
        Ok(prepared) if cleanup.is_ok() => prepared,
        Ok(prepared) => {
            discard_prepared(runtime.client(), prepared.attachment_id)?;
            return Err(("storage_unavailable", "Cannot clean up the prepared image."));
        }
        Err(_) if cleanup.is_err() => {
            return Err(("storage_unavailable", "Cannot clean up the prepared image."));
        }
        Err(error) => return Err(core_error(error)),
    };
    let mut cleanup_guard = PreparedAttachmentGuard {
        client: runtime.client(),
        attachment_id: Some(prepared.attachment_id),
    };
    let result = queue_with_conversation(
        runtime,
        request,
        args,
        "send_image",
        conversation_id,
        SendContent {
            recipients,
            body,
            attachment_ids: vec![prepared.attachment_id],
        },
    )
    .await;
    let queued = matches!(
        &result,
        Ok(value) if value["attachment_ids"]
            .as_array()
            .is_some_and(|ids| {
                let attachment_id = prepared.attachment_id.to_string();
                ids.iter()
                    .any(|id| id.as_str() == Some(attachment_id.as_str()))
            })
    );
    if !queued {
        discard_prepared(runtime.client(), prepared.attachment_id)?;
    }
    cleanup_guard.attachment_id = None;
    result
}

struct PreparedAttachmentGuard<'a> {
    client: &'a Client,
    attachment_id: Option<AttachmentId>,
}

impl Drop for PreparedAttachmentGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.attachment_id
            && discard_prepared(self.client, id).is_err()
        {
            tracing::warn!("failed to discard an unqueued image attachment");
        }
    }
}
async fn send_reaction_text(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
    args: &Value,
) -> Result<Value, (&'static str, &'static str)> {
    let target = id(args, "target_message_id")
        .map(MessageId)
        .map_err(|_| ("invalid_arguments", "target_message_id must be a UUID."))?;
    let conversation_id =
        conversation(args)?.ok_or(("invalid_arguments", "conversation_id is required."))?;
    let body = text(args)?;
    let key = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .ok_or(("invalid_arguments", "idempotency_key is required."))?;
    let request_hash = canonical_request_hash("send_reaction_text", args)?;
    if let Some(replay) =
        lookup_idempotent_command(runtime, request, "send_reaction_text", key, &request_hash)?
    {
        return Ok(replay);
    }
    let effective_conversation = runtime
        .client()
        .conversation_redirect(conversation_id)
        .map_err(core_error)?
        .unwrap_or(conversation_id);
    runtime
        .client()
        .message_by_id(target)
        .map_err(core_error)?
        .ok_or(("not_found", "The target message is unavailable."))?;
    if !runtime
        .client()
        .messages_belong_to_conversation(effective_conversation, &[target])
        .map_err(core_error)?
    {
        return Err(("not_found", "The target message is unavailable."));
    }
    queue_with_conversation(
        runtime,
        request,
        args,
        "send_reaction_text",
        Some(effective_conversation),
        SendContent {
            recipients: runtime
                .client()
                .reply_recipients(target)
                .map_err(core_error)?,
            body,
            attachment_ids: Vec::new(),
        },
    )
    .await
}
struct SendContent {
    recipients: Vec<String>,
    body: String,
    attachment_ids: Vec<AttachmentId>,
}

/// Runs under the runtime's work guard, immediately before a durable command write.
async fn ensure_grant_writable(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
) -> Result<(), (&'static str, &'static str)> {
    if runtime.grant_revoked(request.grant_id).await {
        Err(REVOKED_GRANT)
    } else {
        Ok(())
    }
}

async fn queue(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
    args: &Value,
    tool: &str,
    content: SendContent,
) -> Result<Value, (&'static str, &'static str)> {
    queue_with_conversation(runtime, request, args, tool, conversation(args)?, content).await
}
async fn queue_with_conversation(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
    args: &Value,
    tool: &str,
    conversation_id: Option<ConversationId>,
    content: SendContent,
) -> Result<Value, (&'static str, &'static str)> {
    let key = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .ok_or(("invalid_arguments", "idempotency_key is required."))?;
    let request_hash = canonical_request_hash(tool, args)?;
    if let Some(replay) = lookup_idempotent_command(runtime, request, tool, key, &request_hash)? {
        return Ok(replay);
    }
    validate_explicit_route(args)?;
    let owner = match conversation_id {
        Some(id) => linked_group_owner(runtime, args, id)?,
        None => None,
    };
    let expected_transport = runtime.client().mcp_send_transport(
        &content.recipients,
        &content.body,
        &content.attachment_ids,
    );
    let route = match select_route(
        runtime,
        args,
        expected_transport == peppy_client_core::Transport::Mms,
        owner,
    )
    .await
    {
        Ok(route) => route,
        Err(result) => return Ok(result),
    };
    let conversation_id = match conversation_id {
        Some(id) => id,
        None => runtime
            .client()
            .match_send_conversation(&content.recipients, &route)
            .map_err(core_error)?
            .unwrap_or_else(ConversationId::new),
    };
    ensure_grant_writable(runtime, request).await?;
    let queued = runtime
        .client()
        .queue_mcp_command(McpCommand {
            grant_id: request.grant_id,
            tool: tool.into(),
            idempotency_key: key.into(),
            conversation_id,
            recipients: content.recipients,
            body: content.body,
            attachment_ids: content.attachment_ids,
            route,
            expected_transport,
            request_hash,
        })
        .map_err(|error| {
            if error == peppy_client_core::Error::Conflict {
                (
                    "idempotency_conflict",
                    "The idempotency key was reused with different input.",
                )
            } else {
                core_error(error)
            }
        })?;
    runtime.request_sync();
    Ok(
        json!({"message_id":queued.message_id,"command_id":queued.command_id,"conversation_id":queued.conversation_id,"attachment_ids":queued.attachment_ids,"status":"queued"}),
    )
}
/// Answers a retry with the command already queued under this key, or `None`
/// when the key is new. Reuse with different input is a conflict.
fn lookup_idempotent_command(
    runtime: &Runtime,
    request: &McpWorkerCallRequest,
    tool: &str,
    key: &str,
    request_hash: &[u8],
) -> Result<Option<Value>, (&'static str, &'static str)> {
    let queued = runtime
        .client()
        .lookup_mcp_command(request.grant_id, tool, key, request_hash)
        .map_err(|error| {
            if error == peppy_client_core::Error::Conflict {
                (
                    "idempotency_conflict",
                    "The idempotency key was reused with different input.",
                )
            } else {
                core_error(error)
            }
        })?;
    Ok(queued.map(|queued| {
        json!({"message_id":queued.message_id,"command_id":queued.command_id,"conversation_id":queued.conversation_id,"attachment_ids":queued.attachment_ids,"status":"queued"})
    }))
}
/// The phone that owns a linked RCS group, when the conversation is one and may be sent to.
/// Withdrawn groups and explicit routes to another phone are refused before any route is chosen.
fn linked_group_owner(
    runtime: &Runtime,
    args: &Value,
    conversation_id: ConversationId,
) -> Result<Option<peppy_client_core::DeviceId>, (&'static str, &'static str)> {
    let effective = runtime
        .client()
        .conversation_redirect(conversation_id)
        .map_err(core_error)?
        .unwrap_or(conversation_id);
    let Some(linked) = runtime
        .client()
        .linked_group(effective)
        .map_err(core_error)?
    else {
        return Ok(None);
    };
    check_group_owner(linked.state, linked.owner_device_id, args)
}

/// Whether two gateway ids name the same device. Ids compare as UUIDs, so case and braces do not
/// matter, matching `validate_explicit_route`.
fn same_gateway(a: &str, b: &str) -> bool {
    matches!((Uuid::parse_str(a), Uuid::parse_str(b)), (Ok(a), Ok(b)) if a == b)
}

fn check_group_owner(
    state: peppy_client_core::GroupLinkState,
    owner: Option<peppy_client_core::DeviceId>,
    args: &Value,
) -> Result<Option<peppy_client_core::DeviceId>, (&'static str, &'static str)> {
    if state == peppy_client_core::GroupLinkState::Withdrawn {
        return Err(GROUP_WITHDRAWN);
    }
    let Some(owner) = owner else {
        return Ok(None);
    };
    match args.get("gateway_id").and_then(Value::as_str) {
        Some(explicit) if !same_gateway(explicit, &owner.to_string()) => Err(GROUP_ON_OTHER_PHONE),
        _ => Ok(Some(owner)),
    }
}

async fn select_route(
    runtime: &Runtime,
    args: &Value,
    mms: bool,
    owner: Option<peppy_client_core::DeviceId>,
) -> Result<GatewayRoute, Value> {
    let views = runtime.gateway_views().await.map_err(|_| {
        error_result(
            "no_gateway",
            "No current SMS/MMS gateway route is available.",
        )
    })?;
    select_route_from_views(&views, args, mms, owner)
}

fn select_route_from_views(
    views: &[GatewayView],
    args: &Value,
    mms: bool,
    owner: Option<peppy_client_core::DeviceId>,
) -> Result<GatewayRoute, Value> {
    let eligible: Vec<&GatewayView> = views
        .iter()
        .filter(|view| owner.is_none_or(|owner| same_gateway(&view.id, &owner.to_string())))
        .filter(|view| {
            peppy_client_core::DeviceId::from_str(&view.id).is_ok()
                && !view.sim_id.is_empty()
                && view.sim_id.len() <= 256
                && view.supports_sms
                && (!mms || view.supports_mms)
                && !view.setting_up
                && !matches!(
                    view.availability,
                    GatewayAvailability::Offline
                        | GatewayAvailability::NeverConnected
                        | GatewayAvailability::SettingUp
                        | GatewayAvailability::NoSmsSim
                        | GatewayAvailability::SmsUnavailable
                        | GatewayAvailability::UnsupportedPlatform
                )
        })
        .collect();
    let view = match (
        args.get("gateway_id").and_then(Value::as_str),
        args.get("sim_id").and_then(Value::as_str),
    ) {
        (Some(id), Some(sim)) => eligible
            .into_iter()
            .find(|view| same_gateway(&view.id, id) && view.sim_id == sim)
            .ok_or_else(|| {
                if views.iter().any(|view| {
                    same_gateway(&view.id, id)
                        && view.availability == GatewayAvailability::SettingUp
                }) {
                    error_result(
                        "no_gateway",
                        "The selected phone is still setting up; choose another route.",
                    )
                } else {
                    error_result("no_gateway", "The selected gateway route is not eligible.")
                }
            })?,
        (None, None) if eligible.len() == 1 => eligible[0],
        (None, None) if eligible.is_empty() => {
            let message = if views
                .iter()
                .any(|view| view.availability == GatewayAvailability::SettingUp)
            {
                "A phone is still setting up, so no SMS/MMS gateway route is available yet."
            } else {
                "No current SMS/MMS gateway route is available."
            };
            return Err(error_result("no_gateway", message));
        }
        _ => {
            let routes: Vec<_> = eligible.iter().take(MAX_ROUTE_CHOICES).map(|view| {
                let mut supported_types = vec!["sms"];
                if view.supports_mms { supported_types.push("mms"); }
                json!({"gateway_id":view.id,"sim_id":view.sim_id,"supported_types":supported_types})
            }).collect();
            let detail = json!({"code":"gateway_selection_required","message":"Select gateway_id and sim_id from routes.","routes":routes,"has_more":eligible.len() > MAX_ROUTE_CHOICES});
            return Err(
                json!({"content":[{"type":"text","text":detail.to_string()}],"isError":true}),
            );
        }
    };
    Ok(GatewayRoute::Carrier {
        gateway_device_id: peppy_client_core::DeviceId::from_str(&view.id).map_err(|_| {
            error_result(
                "no_gateway",
                "No current SMS/MMS gateway route is available.",
            )
        })?,
        subscription_id: view.sim_id.clone(),
    })
}
fn conversation(args: &Value) -> Result<Option<ConversationId>, (&'static str, &'static str)> {
    args.get("conversation_id")
        .map(|value| {
            value
                .as_str()
                .ok_or(("invalid_arguments", "conversation_id must be a UUID."))
                .and_then(|value| {
                    Uuid::parse_str(value)
                        .map(ConversationId)
                        .map_err(|_| ("invalid_arguments", "conversation_id must be a UUID."))
                })
        })
        .transpose()
}

fn validate_explicit_route(args: &Value) -> Result<(), (&'static str, &'static str)> {
    match (args.get("gateway_id"), args.get("sim_id")) {
        (None, None) => Ok(()),
        (Some(Value::String(gateway_id)), Some(Value::String(sim_id)))
            if Uuid::parse_str(gateway_id).is_ok() && !sim_id.is_empty() && sim_id.len() <= 256 =>
        {
            Ok(())
        }
        _ => Err((
            "invalid_arguments",
            "gateway_id and sim_id must be a valid explicit route.",
        )),
    }
}

fn optional_text(args: &Value) -> Result<String, (&'static str, &'static str)> {
    match args.get("text") {
        None => Ok(String::new()),
        Some(Value::String(value)) if value.len() <= 64 * 1024 => Ok(value.clone()),
        _ => Err((
            "invalid_arguments",
            "text must be at most 65536 characters.",
        )),
    }
}

fn write_private_scratch(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    use std::io::Write;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(error) = result {
        return match fs::remove_file(path) {
            Ok(()) => Err(error),
            Err(cleanup) if cleanup.kind() == std::io::ErrorKind::NotFound => Err(error),
            Err(_) => Err(std::io::Error::other("cannot clean up prepared image")),
        };
    }
    Ok(())
}

fn discard_prepared(
    client: &Client,
    attachment_id: AttachmentId,
) -> Result<(), (&'static str, &'static str)> {
    match client.discard_unreferenced_attachment(attachment_id) {
        Ok(true) => Ok(()),
        Ok(false) | Err(_) => Err((
            "storage_unavailable",
            "Cannot discard the unqueued prepared image.",
        )),
    }
}

fn canonical_request_hash(
    tool: &str,
    args: &Value,
) -> Result<Vec<u8>, (&'static str, &'static str)> {
    serde_json::to_vec(&(tool, args))
        .map(|request| Sha256::digest(request).to_vec())
        .map_err(|_| ("invalid_arguments", "arguments are invalid."))
}
fn recipients(args: &Value) -> Result<Vec<String>, (&'static str, &'static str)> {
    let values = args
        .get("recipients")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty() && items.len() <= 20)
        .ok_or((
            "invalid_arguments",
            "recipients must contain 1 to 20 phone numbers.",
        ))?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|item| !item.is_empty() && item.len() <= 256)
                .map(str::to_owned)
                .ok_or((
                    "invalid_arguments",
                    "recipients must contain phone numbers.",
                ))
        })
        .collect()
}
fn text(args: &Value) -> Result<String, (&'static str, &'static str)> {
    args.get("text")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 64 * 1024)
        .map(str::to_owned)
        .ok_or(("invalid_arguments", "text is required."))
}
async fn decode_inline_image(value: &str) -> Result<Vec<u8>, (&'static str, &'static str)> {
    let encoded = value
        .split_once(";base64,")
        .map(|(_, value)| value)
        .ok_or(("invalid_arguments", "image must be inline base64."))?;
    if encoded.len() > (MAX_ATTACHMENT_BYTES as usize).div_ceil(3) * 4 {
        return Err(("invalid_arguments", "image exceeds the inline limit."));
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| ("invalid_arguments", "image is not valid base64."))?;
    validate_raster_image(&bytes).await?;
    Ok(bytes)
}

async fn validate_raster_image(bytes: &[u8]) -> Result<&'static str, (&'static str, &'static str)> {
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES || raster_mime(bytes).is_none() {
        return Err((
            "invalid_arguments",
            "image must be a bounded PNG, JPEG, or WebP.",
        ));
    }
    let mime = raster_mime(bytes).expect("checked above");
    let bytes = bytes.to_vec();
    let permit = IMAGE_DECODE_SLOTS
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ("storage_unavailable", "The image decoder is unavailable."))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| ("invalid_arguments", "image is malformed."))?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
        limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
        limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOCATION);
        reader.limits(limits);
        let image = reader.decode().map_err(|_| {
            (
                "invalid_arguments",
                "image dimensions or allocation exceed the limit.",
            )
        })?;
        debug_assert!(
            image.width() <= MAX_IMAGE_DIMENSION && image.height() <= MAX_IMAGE_DIMENSION
        );
        Ok(mime)
    })
    .await
    .map_err(|_| ("storage_unavailable", "The image decoder is unavailable."))?
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({"name":name,"description":description,"inputSchema":input_schema})
}
fn write_schema(reaction: bool) -> Value {
    let mut schema = if reaction {
        json!({"type":"object","required":["conversation_id","target_message_id","text","idempotency_key"],"properties":{"conversation_id":{"type":"string","format":"uuid"},"target_message_id":{"type":"string","format":"uuid"},"text":{"type":"string","minLength":1,"maxLength":65536},"idempotency_key":{"type":"string","minLength":1,"maxLength":256}},"additionalProperties":false})
    } else {
        json!({"type":"object","required":["recipients","text","idempotency_key"],"properties":{"conversation_id":{"type":"string","format":"uuid"},"recipients":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"string"}},"text":{"type":"string","minLength":1,"maxLength":65536},"idempotency_key":{"type":"string","minLength":1,"maxLength":256}},"additionalProperties":false})
    };
    schema["properties"]["gateway_id"] = json!({"type":"string","format":"uuid"});
    schema["properties"]["sim_id"] = json!({"type":"string","minLength":1,"maxLength":256});
    schema
}
fn image_schema() -> Value {
    json!({"type":"object","required":["recipients","image","idempotency_key"],"properties":{"conversation_id":{"type":"string","format":"uuid"},"gateway_id":{"type":"string","format":"uuid"},"sim_id":{"type":"string"},"recipients":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"string"}},"text":{"type":"string","maxLength":65536},"image":{"type":"string","description":"inline PNG, JPEG, or WebP data URL"},"idempotency_key":{"type":"string","minLength":1,"maxLength":256}},"additionalProperties":false})
}
fn id(args: &Value, field: &str) -> Result<Uuid, ()> {
    args.get(field)
        .and_then(Value::as_str)
        .ok_or(())
        .and_then(|value| Uuid::parse_str(value).map_err(|_| ()))
}
fn bounded_limit(args: &Value, maximum: usize) -> Result<usize, (&'static str, &'static str)> {
    let value = match args.get("limit") {
        None => maximum as u64,
        Some(value) => value
            .as_u64()
            .ok_or(("invalid_arguments", "limit must be an integer."))?,
    };
    usize::try_from(value)
        .ok()
        .filter(|value| *value > 0 && *value <= maximum)
        .ok_or(("invalid_arguments", "limit is outside the allowed range."))
}
fn raster_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}
/// Refusals for linked RCS groups, shared by the owner check and the core error mapping.
const GROUP_WITHDRAWN: (&str, &str) = ("group_withdrawn", "This RCS group is no longer active.");
const GROUP_ON_OTHER_PHONE: (&str, &str) = (
    "invalid_route",
    "This RCS group is linked on another phone.",
);

fn core_error(error: peppy_client_core::Error) -> (&'static str, &'static str) {
    match error {
        peppy_client_core::Error::GroupMembersChanged => (
            "group_members_changed",
            "The group's members changed; reload the conversation and retry.",
        ),
        peppy_client_core::Error::InvalidRequest("group withdrawn") => GROUP_WITHDRAWN,
        peppy_client_core::Error::InvalidRequest("group route") => GROUP_ON_OTHER_PHONE,
        peppy_client_core::Error::InvalidRequest(_) => {
            ("invalid_arguments", "The supplied arguments are invalid.")
        }
        peppy_client_core::Error::Conflict => (
            "idempotency_conflict",
            "The idempotency key was reused with different input.",
        ),
        peppy_client_core::Error::NotFound => {
            ("not_found", "The requested local item is unavailable.")
        }
        _ => ("core_error", "Local data is unavailable."),
    }
}
fn send_state_label(state: SendState) -> &'static str {
    match state {
        SendState::QueuedLocal => "queuedlocal",
        SendState::AcceptedServer => "acceptedserver",
        SendState::PersistedGateway => "persistedgateway",
        SendState::AttemptRecorded => "attemptrecorded",
        SendState::SubmittedToOs => "submittedtoos",
        SendState::Sent => "sent",
        SendState::Delivered => "delivered",
        SendState::FailedBeforeSubmission => "failedbeforesubmission",
        SendState::FailedConfirmed => "failedconfirmed",
        SendState::OutcomeUnknown => "outcomeunknown",
    }
}
fn success(value: Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}],"isError":false})
}

fn serialized_success_len(value: &Value) -> usize {
    serde_json::to_vec(&success(value.clone()))
        .map(|value| value.len())
        .unwrap_or(usize::MAX)
}

fn escaped_json_string_content_len(value: &Value) -> usize {
    serde_json::to_string(&value.to_string())
        .map(|value| value.len().saturating_sub(2))
        .unwrap_or(usize::MAX)
}
fn error_result(code: &str, message: &str) -> Value {
    json!({"content":[{"type":"text","text":json!({"code":code,"message":message}).to_string()}],"isError":true})
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_RECIPIENT: &str = "+14155552671";

    async fn routing_fixture() -> (tempfile::TempDir, Runtime, tokio::task::JoinHandle<()>) {
        routing_fixture_with_phones(Vec::new()).await
    }

    /// As `routing_fixture`, plus `others` as further gateway phones, each with its own SIM.
    async fn routing_fixture_with_phones(
        others: Vec<Uuid>,
    ) -> (tempfile::TempDir, Runtime, tokio::task::JoinHandle<()>) {
        let directory = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runtime = Runtime::test_runtime_for_registry(
            directory.path().to_owned(),
            format!("http://{}", listener.local_addr().unwrap()),
        );
        let device = runtime.device_id();
        let mut devices =
            vec![json!({"device_id":device,"role":"gateway","kind":"android","revoked":false})];
        let mut capabilities = vec![
            json!({"device_id":device,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available","mms_content_version":2}]}}),
        ];
        for other in others {
            devices
                .push(json!({"device_id":other,"role":"gateway","kind":"android","revoked":false}));
            capabilities.push(json!({"device_id":other,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim-2","sms":"available","mms":"available","mms_content_version":2}]}}));
        }
        let devices = json!({"devices":devices});
        let capabilities = json!({"capabilities":capabilities});
        let app = axum::Router::new()
            .route(
                "/v1/devices",
                axum::routing::get(move || async move { axum::Json(devices) }),
            )
            .route(
                "/v1/capabilities",
                axum::routing::get(move || async move { axum::Json(capabilities) }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (directory, runtime, server)
    }

    fn capture_test_message(
        client: &Client,
        conversation_id: ConversationId,
        provider: &str,
    ) -> peppy_client_core::Captured {
        client
            .capture_incoming(peppy_client_core::IncomingSms {
                conversation_id: Some(conversation_id),
                sender_address: TEST_RECIPIENT.into(),
                body: provider.into(),
                provider_message_id: Some(provider.into()),
                imported: false,
            })
            .unwrap()
    }

    fn seed_rcs_conversation(runtime: &Runtime, conversation_id: ConversationId) {
        use peppy_client_core::{
            RcsCapabilityState, RcsEligibility, RcsEligibilityProjection, RcsLinkStatusEvent,
        };
        capture_test_message(runtime.client(), conversation_id, "rcs");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let gateway_device_id = runtime.device_id();
        runtime
            .client()
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id,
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
                    conversation_id,
                    gateway_device_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: now,
                }],
                now,
            )
            .unwrap();
    }

    fn send_request(runtime: &Runtime, name: &str, arguments: Value) -> McpWorkerCallRequest {
        McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id: Uuid::new_v4(),
            scopes: vec![McpScope::MessagesSend],
            request: json!({"params":{"name":name,"arguments":arguments}}),
        }
    }

    fn result_value(result: &Value) -> Value {
        assert_ne!(result["isError"], true, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn send_message_without_conversation_reuses_rcs_thread() {
        let (_directory, runtime, server) = routing_fixture().await;
        let rcs = ConversationId::new();
        seed_rcs_conversation(&runtime, rcs);
        let request = send_request(
            &runtime,
            "send_message",
            json!({"recipients":[TEST_RECIPIENT],"text":"hello","idempotency_key":"implicit"}),
        );
        let result = result_value(&call_tool(&runtime, &request).await.unwrap());
        assert_eq!(result["conversation_id"], json!(rcs));
        server.abort();
    }

    #[tokio::test]
    async fn send_message_redirects_sibling_and_replays_receipt() {
        let (_directory, runtime, server) = routing_fixture().await;
        let rcs = ConversationId::new();
        seed_rcs_conversation(&runtime, rcs);
        let sibling = ConversationId::new();
        capture_test_message(runtime.client(), sibling, "sibling");
        let request = send_request(
            &runtime,
            "send_message",
            json!({"conversation_id":sibling,"recipients":[TEST_RECIPIENT],"text":"hello","idempotency_key":"explicit","gateway_id":runtime.device_id(),"sim_id":"sim-1"}),
        );
        let result = result_value(&call_tool(&runtime, &request).await.unwrap());
        assert_eq!(result["conversation_id"], json!(rcs));
        assert_eq!(
            result_value(&call_tool(&runtime, &request).await.unwrap()),
            result
        );
        server.abort();
    }

    #[tokio::test]
    async fn reaction_accepts_message_from_merged_child() {
        let (_directory, runtime, server) = routing_fixture().await;
        let first = ConversationId::new();
        let second = ConversationId::new();
        let (survivor, child) = if first.to_string() < second.to_string() {
            (first, second)
        } else {
            (second, first)
        };
        capture_test_message(runtime.client(), survivor, "survivor");
        let target = capture_test_message(runtime.client(), child, "child");
        for _ in 0..100 {
            if !runtime.client().converge_conversations(16).unwrap() {
                break;
            }
        }
        assert_eq!(
            runtime.client().conversation_redirect(child).unwrap(),
            Some(survivor)
        );
        let request = send_request(
            &runtime,
            "send_reaction_text",
            json!({"conversation_id":survivor,"target_message_id":target.message_id,"text":"liked","idempotency_key":"reaction"}),
        );
        let result = result_value(&call_tool(&runtime, &request).await.unwrap());
        assert_eq!(result["conversation_id"], json!(survivor));
        server.abort();
    }

    #[tokio::test]
    async fn reaction_replays_original_receipt_after_child_merge() {
        let (_directory, runtime, server) = routing_fixture().await;
        let first = ConversationId::new();
        let second = ConversationId::new();
        let (survivor, child) = if first.to_string() < second.to_string() {
            (first, second)
        } else {
            (second, first)
        };
        let target = capture_test_message(runtime.client(), child, "child");
        let request = send_request(
            &runtime,
            "send_reaction_text",
            json!({"conversation_id":child,"target_message_id":target.message_id,"text":"liked","idempotency_key":"reaction-before-merge"}),
        );
        let original = result_value(&call_tool(&runtime, &request).await.unwrap());
        assert_eq!(original["conversation_id"], json!(child));
        capture_test_message(runtime.client(), survivor, "survivor");
        for _ in 0..100 {
            if !runtime.client().converge_conversations(16).unwrap() {
                break;
            }
        }
        assert_eq!(
            runtime.client().conversation_redirect(child).unwrap(),
            Some(survivor)
        );
        assert_eq!(
            result_value(&call_tool(&runtime, &request).await.unwrap()),
            original
        );
        server.abort();
    }

    #[test]
    fn catalogue_filters_write_tools_and_never_advertises_partial_grants() {
        let read = list_tools(&[McpScope::ConversationsRead]);
        let names: Vec<_> = read["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"list_conversations"));
        assert!(!names.contains(&"send_message"));
        let image_only = list_tools(&[McpScope::MediaSend]);
        assert!(
            image_only["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "send_image")
        );
        assert!(
            !image_only["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "send_message")
        );
    }

    #[tokio::test]
    async fn inline_image_rejects_svg_and_oversize_content() {
        assert!(
            decode_inline_image("data:image/svg+xml;base64,PHN2Zy8+")
                .await
                .is_err()
        );
        assert!(raster_mime(b"<svg").is_none());
    }

    #[tokio::test]
    async fn decoder_rejects_truncated_raster_bytes() {
        assert!(
            decode_inline_image("data:image/png;base64,iVBORw0KGgo=")
                .await
                .is_err()
        );
    }

    #[test]
    fn image_schema_requires_image() {
        let schema = image_schema();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "image")
        );
    }

    #[test]
    fn all_send_schemas_accept_explicit_route_fields() {
        for schema in [write_schema(false), write_schema(true), image_schema()] {
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["properties"]["gateway_id"]["format"], "uuid");
            assert_eq!(schema["properties"]["sim_id"]["type"], "string");
        }
    }

    #[test]
    fn malformed_explicit_routes_and_limits_are_rejected_before_queueing() {
        assert!(bounded_limit(&json!({"limit":"100"}), MAX_MESSAGES).is_err());
        assert!(bounded_limit(&json!({"limit":0}), MAX_MESSAGES).is_err());
        assert!(validate_explicit_route(&json!({"gateway_id":Uuid::new_v4()})).is_err());
        assert!(validate_explicit_route(&json!({"gateway_id":4,"sim_id":"sim-1"})).is_err());
        assert!(
            validate_explicit_route(&json!({"gateway_id":Uuid::new_v4(),"sim_id":""})).is_err()
        );
    }

    #[test]
    fn optional_contact_fields_reject_non_strings() {
        for field in ["book_id", "query"] {
            assert_eq!(optional_contact_string(&json!({}), field), Ok(None));
            for value in [json!(null), json!(false), json!(12), json!({})] {
                let args = json!({(field): value});
                assert_eq!(
                    optional_contact_string(&args, field).unwrap_err().0,
                    "invalid_arguments"
                );
            }
            let args = json!({(field): ""});
            assert_eq!(optional_contact_string(&args, field), Ok(Some("")));
        }
    }

    #[tokio::test]
    async fn dispatch_rejects_malformed_routes_without_queueing_text_or_reactions() {
        use peppy_client_core::IncomingSms;

        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::test_runtime_for_registry(
            directory.path().to_owned(),
            "http://127.0.0.1:1".into(),
        );
        let request = |name, arguments| McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id: Uuid::new_v4(),
            scopes: vec![McpScope::MessagesSend],
            request: json!({"params":{"name":name,"arguments":arguments}}),
        };
        let text = call_tool(
            &runtime,
            &request(
                "send_message",
                json!({"recipients":["15551234567"],"text":"hello","idempotency_key":"text","gateway_id":null,"sim_id":false}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(text["isError"], true);
        assert_eq!(tool_error_code(&text), "invalid_arguments");
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), 1);

        let incoming = runtime
            .client()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "15551234567".into(),
                body: "incoming".into(),
                provider_message_id: Some("reaction-target".into()),
                imported: false,
            })
            .unwrap();
        let outbox_before_reaction = runtime.client().pending_outbox_count().unwrap();
        let reaction = call_tool(
            &runtime,
            &request(
                "send_reaction_text",
                json!({"conversation_id":incoming.conversation_id,"target_message_id":incoming.message_id,"text":"ok","idempotency_key":"reaction","gateway_id":Uuid::new_v4()}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(reaction["isError"], true);
        assert_eq!(tool_error_code(&reaction), "invalid_arguments");
        assert_eq!(
            runtime.client().pending_outbox_count().unwrap(),
            outbox_before_reaction
        );
    }

    #[tokio::test]
    async fn no_route_image_dispatch_discards_the_prepared_attachment() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::test_runtime_for_registry(
            directory.path().to_owned(),
            "http://127.0.0.1:1".into(),
        );
        let image = png(1, 1);
        let request = McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id: Uuid::new_v4(),
            scopes: vec![McpScope::MediaSend],
            request: json!({"params":{"name":"send_image","arguments":{"recipients":["15551234567"],"image":format!("data:image/png;base64,{}", STANDARD.encode(image)),"idempotency_key":"no-route"}}}),
        };
        let before = file_inventory(directory.path());
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(tool_error_code(&result), "no_gateway");
        assert_eq!(file_inventory(directory.path()), before);
        let repeated = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(tool_error_code(&repeated), "no_gateway");
        assert_eq!(file_inventory(directory.path()), before);
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn cancelled_image_route_lookup_discards_prepared_media() {
        let directory = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runtime = Arc::new(Runtime::test_runtime_for_registry(
            directory.path().to_owned(),
            format!("http://{}", listener.local_addr().unwrap()),
        ));
        let request = McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id: Uuid::new_v4(),
            scopes: vec![McpScope::MediaSend],
            request: json!({"params":{"name":"send_image","arguments":{"recipients":["15551234567"],"image":format!("data:image/png;base64,{}", STANDARD.encode(png(1, 1))),"idempotency_key":"cancel-route"}}}),
        };
        let before = file_inventory(directory.path());
        let worker = runtime.clone();
        let task = tokio::spawn(async move {
            let _work = worker.work_guard().await;
            call_tool(&worker, &request).await
        });
        let (connection, _) =
            tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(connection);
        assert_eq!(file_inventory(directory.path()), before);
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn revoked_grant_refuses_new_writes_and_replays_its_receipt() {
        use peppy_client_core::Transport;

        let directory = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::test_runtime_for_registry(
            directory.path().to_owned(),
            "http://127.0.0.1:1".into(),
        );
        let grants = Arc::new(tokio::sync::Mutex::new(
            crate::registry::OrderedSet::default(),
        ));
        runtime.attach_grant_fence(grants.clone());
        let grant_id = Uuid::new_v4();
        let request = |name, arguments| McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id,
            scopes: vec![McpScope::MessagesSend, McpScope::MediaSend],
            request: json!({"params":{"name":name,"arguments":arguments}}),
        };
        let arguments =
            json!({"recipients":["15551234567"],"text":"hello","idempotency_key":"replay"});
        let request_hash = canonical_request_hash("send_message", &arguments).unwrap();
        let receipt = runtime
            .client()
            .queue_mcp_command(McpCommand {
                grant_id,
                tool: "send_message".into(),
                idempotency_key: "replay".into(),
                conversation_id: ConversationId::new(),
                recipients: vec!["15551234567".into()],
                body: "hello".into(),
                attachment_ids: Vec::new(),
                route: GatewayRoute::Carrier {
                    gateway_device_id: peppy_client_core::DeviceId::new(),
                    subscription_id: "sim-1".into(),
                },
                expected_transport: Transport::Sms,
                request_hash,
            })
            .unwrap();
        grants.lock().await.insert(crate::registry::RevokedGrant {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id,
        });

        let replay = call_tool(&runtime, &request("send_message", arguments))
            .await
            .unwrap();
        let replayed: Value =
            serde_json::from_str(replay["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(replayed["status"], "queued");
        assert_eq!(replayed["message_id"], json!(receipt.message_id));

        let outbox = runtime.client().pending_outbox_count().unwrap();
        let before = file_inventory(directory.path());
        let image = png(1, 1);
        let refused = call_tool(
            &runtime,
            &request(
                "send_image",
                json!({"recipients":["15551234567"],"image":format!("data:image/png;base64,{}", STANDARD.encode(image)),"idempotency_key":"fresh"}),
            ),
        )
        .await;
        assert!(matches!(refused, Err(ToolError::Revoked)));
        assert_eq!(file_inventory(directory.path()), before);
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox);
    }

    fn tool_error_code(result: &Value) -> String {
        let detail: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        detail["code"].as_str().unwrap().to_owned()
    }

    fn file_inventory(path: &std::path::Path) -> Vec<std::path::PathBuf> {
        fn visit(
            root: &std::path::Path,
            path: &std::path::Path,
            files: &mut Vec<std::path::PathBuf>,
        ) {
            for entry in fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    visit(root, &path, files);
                } else {
                    files.push(path.strip_prefix(root).unwrap().to_owned());
                }
            }
        }
        let mut files = Vec::new();
        visit(path, path, &mut files);
        files.sort();
        files
    }

    fn gateway(id: String, sim: &str, mms: bool) -> GatewayView {
        serde_json::from_value(json!({"id":id,"name":"private phone name","simId":sim,
            "online":true,"simulated":false,"supportsSms":true,"supportsMms":mms,
            "availability":"connected"}))
        .unwrap()
    }

    #[test]
    fn route_selection_error_exposes_only_bounded_validated_runtime_choices() {
        let mut views: Vec<_> = (0..MAX_ROUTE_CHOICES + 1)
            .map(|_| gateway(Uuid::new_v4().to_string(), "sim-1", true))
            .collect();
        views.push(gateway("invalid uuid".into(), "sim-1", true));
        views.push(gateway(Uuid::new_v4().to_string(), "", true));
        let result = select_route_from_views(&views, &json!({}), true, None).unwrap_err();
        assert_eq!(result["isError"], true);
        let detail: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(detail["code"], "gateway_selection_required");
        assert_eq!(detail["has_more"], true);
        let routes = detail["routes"].as_array().unwrap();
        assert_eq!(routes.len(), MAX_ROUTE_CHOICES);
        for route in routes {
            assert_eq!(route.as_object().unwrap().len(), 3);
            assert_eq!(route["supported_types"], json!(["sms", "mms"]));
            assert!(select_route_from_views(&views, route, true, None).is_ok());
        }
        assert!(!result.to_string().contains("private phone name"));
        let result = select_route_from_views(
            &[gateway(Uuid::new_v4().to_string(), "sms-only", false)],
            &json!({}),
            true,
            None,
        )
        .unwrap_err();
        let detail: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(detail["code"], "no_gateway");
    }

    #[test]
    fn setting_up_gateway_is_never_selected_and_the_error_says_why() {
        let setting_up_id = Uuid::new_v4().to_string();
        let setting_up: GatewayView = serde_json::from_value(json!({
            "id":setting_up_id,"name":"private phone name","simId":"","online":true,
            "simulated":false,"supportsSms":false,"supportsMms":false,
            "availability":"setting_up","settingUp":true
        }))
        .unwrap();
        let delayed_setting_up: GatewayView = serde_json::from_value(json!({
            "id":Uuid::new_v4().to_string(),"name":"private phone name","simId":"sim-7","online":false,
            "simulated":false,"supportsSms":true,"supportsMms":true,
            "availability":"delayed","settingUp":true
        }))
        .unwrap();
        let result =
            select_route_from_views(&[delayed_setting_up], &json!({}), false, None).unwrap_err();
        let detail: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(detail["code"], "no_gateway");

        let only_setting_up = vec![setting_up.clone()];
        let result =
            select_route_from_views(&only_setting_up, &json!({}), false, None).unwrap_err();
        let detail: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(detail["code"], "no_gateway");
        assert!(detail["message"].as_str().unwrap().contains("setting up"));
        assert!(!result.to_string().contains("private phone name"));

        let ready = gateway(Uuid::new_v4().to_string(), "sim-1", true);
        let mixed = vec![setting_up.clone(), ready.clone()];
        let Ok(GatewayRoute::Carrier {
            gateway_device_id,
            subscription_id,
        }) = select_route_from_views(&mixed, &json!({}), true, None)
        else {
            panic!("the single ready route should be selected");
        };
        assert_eq!(gateway_device_id.to_string(), ready.id);
        assert_eq!(subscription_id, "sim-1");

        let result = select_route_from_views(
            &mixed,
            &json!({"gateway_id": setting_up_id, "sim_id": ""}),
            true,
            None,
        )
        .unwrap_err();
        let detail: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(detail["code"], "no_gateway");
        assert!(
            detail["message"]
                .as_str()
                .unwrap()
                .contains("still setting up")
        );
        assert!(!result.to_string().contains("private phone name"));
    }

    #[test]
    fn linked_group_route_is_the_owner_phone_or_no_route() {
        use peppy_client_core::DeviceId;

        let owner = DeviceId::new();
        let owner_view = gateway(owner.to_string(), "sim-2", true);
        let other_view = gateway(Uuid::new_v4().to_string(), "sim-1", true);
        let views = vec![other_view.clone(), owner_view.clone()];

        // Without gateway_id, a multi-phone vault picks the owner instead of asking.
        let Ok(GatewayRoute::Carrier {
            gateway_device_id,
            subscription_id,
        }) = select_route_from_views(&views, &json!({}), true, Some(owner))
        else {
            panic!("the link owner should be selected");
        };
        assert_eq!(gateway_device_id, owner);
        assert_eq!(subscription_id, "sim-2");

        // An owner that cannot send leaves no route; another phone is never picked.
        let offline_owner: GatewayView = serde_json::from_value(json!({
            "id":owner.to_string(),"name":"private phone name","simId":"sim-2","online":false,
            "simulated":false,"supportsSms":true,"supportsMms":true,"availability":"offline"
        }))
        .unwrap();
        let result = select_route_from_views(
            &[offline_owner, other_view.clone()],
            &json!({}),
            true,
            Some(owner),
        )
        .unwrap_err();
        assert_eq!(tool_error_code(&result), "no_gateway");

        // Without a linked owner the ordinary multi-phone selection still applies.
        let result = select_route_from_views(&views, &json!({}), true, None).unwrap_err();
        assert_eq!(tool_error_code(&result), "gateway_selection_required");
    }

    #[test]
    fn linked_group_owner_check_refuses_withdrawn_and_other_phone_routes() {
        use peppy_client_core::{DeviceId, GroupLinkState};

        let owner = DeviceId::new();
        let other = DeviceId::new();
        let none = json!({});
        let to_owner = json!({"gateway_id":owner.to_string(),"sim_id":"sim-1"});
        let to_other = json!({"gateway_id":other.to_string(),"sim_id":"sim-1"});

        assert_eq!(
            check_group_owner(GroupLinkState::Live, Some(owner), &none),
            Ok(Some(owner))
        );
        assert_eq!(
            check_group_owner(GroupLinkState::Live, Some(owner), &to_owner),
            Ok(Some(owner))
        );
        assert_eq!(
            check_group_owner(GroupLinkState::Live, Some(owner), &to_other),
            Err(GROUP_ON_OTHER_PHONE)
        );
        // Uppercase UUID text names the same phone, as validate_explicit_route accepts it.
        let uppercase_owner =
            json!({"gateway_id":owner.to_string().to_uppercase(),"sim_id":"sim-1"});
        assert_eq!(
            check_group_owner(GroupLinkState::Live, Some(owner), &uppercase_owner),
            Ok(Some(owner))
        );
        assert_eq!(
            check_group_owner(GroupLinkState::Withdrawn, Some(owner), &to_owner),
            Err(GROUP_WITHDRAWN)
        );
        assert_eq!(
            check_group_owner(GroupLinkState::Withdrawn, None, &none),
            Err(GROUP_WITHDRAWN)
        );
        assert_eq!(
            check_group_owner(GroupLinkState::Live, None, &to_other),
            Ok(None)
        );
    }

    #[test]
    fn group_send_errors_map_to_stable_codes() {
        assert_eq!(
            core_error(peppy_client_core::Error::GroupMembersChanged),
            (
                "group_members_changed",
                "The group's members changed; reload the conversation and retry."
            )
        );
        assert_eq!(
            core_error(peppy_client_core::Error::InvalidRequest("group withdrawn")),
            GROUP_WITHDRAWN
        );
        assert_eq!(
            core_error(peppy_client_core::Error::InvalidRequest("group route")),
            GROUP_ON_OTHER_PHONE
        );
        assert_eq!(
            core_error(peppy_client_core::Error::InvalidRequest("group split")),
            ("invalid_arguments", "The supplied arguments are invalid.")
        );
    }

    const GROUP_SELF: &str = "+14155550100";
    const GROUP_OTHER_MEMBER: &str = "+14155552672";
    const GROUP_MEMBERS: [&str; 2] = [TEST_RECIPIENT, GROUP_OTHER_MEMBER];
    const GROUP_GOOGLE_ID: &str = "g-weekend";

    fn test_now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    /// Google's member digest: SHA-256 of the sorted non-self numbers joined by LF.
    fn group_digest(members: &[&str]) -> String {
        let mut sorted = members.to_vec();
        sorted.sort_unstable();
        STANDARD.encode(Sha256::digest(sorted.join("\n").as_bytes()))
    }

    fn group_participant(number: &str, is_self: bool) -> Value {
        json!({
            "participant_id": format!("p-{number}"),
            "identifier_type": 1,
            "raw_number": number,
            "formatted_number": number,
            "participant_id_present": true,
            "number_present": true,
            "visible": true,
            "self": is_self,
            "canonical_address": number,
            "canonical_address_present": true,
            "display_name": "",
        })
    }

    /// A complete candidate snapshot; an empty one withdraws every group it had.
    fn group_snapshot(conversations: Vec<Value>) -> String {
        json!({
            "code": "conversation_candidate_snapshot",
            "snapshot_token": "1:2:1",
            "generation": 1,
            "stream_epoch": 2,
            "revision": 1,
            "run_incarnation": "run",
            "pairing_evidence_id": "pairing",
            "complete": true,
            "conversations": conversations,
        })
        .to_string()
    }

    fn group_entry(members: &[&str], at: i64) -> Value {
        let mut participants = vec![group_participant(GROUP_SELF, true)];
        participants.extend(
            members
                .iter()
                .map(|number| group_participant(number, false)),
        );
        json!({
            "google_conversation_id": GROUP_GOOGLE_ID,
            "conversation_type": 2,
            "conversation_status": 1,
            "classification": "eligible",
            "group": true,
            "visible_non_self_count": members.len(),
            "last_message_ms": at,
            "participants": participants,
            "name": "Weekend",
            "is_group_chat": true,
            "read_only": false,
            "invisible_participant_count": 0,
            "member_digest": group_digest(members),
        })
    }

    /// A fresh observation of the group from this phone's SIM, proving its roster as linked.
    fn group_observation(members: &[&str], at: i64) -> peppy_client_core::RcsMappingObservation {
        use peppy_client_core::{
            NativeCarrierRouteBinding, NativeOwnNumberSource, NativeRcsEvidence, NativeRcsLifetime,
            NativeRcsOutgoing, NativeRcsSimPayload, NativeSettingsCurrentness,
            NativeSettingsProvenance, RcsConversationType, RcsLinkState, RcsMappingObservation,
            RcsParticipantObservation, RcsSendMode,
        };
        let sim_outgoing = || NativeRcsOutgoing {
            outgoing_id: "google-outgoing".into(),
            sim_participant_id: "google-outgoing".into(),
            own_identity_raw: GROUP_SELF.into(),
            sim_payload: NativeRcsSimPayload {
                two: 2,
                sim_number: 7,
            },
            rcs_chats_enabled: true,
        };
        let participants = std::iter::once(RcsParticipantObservation {
            identity: GROUP_SELF.into(),
            google_participant_id: "p-self".into(),
            identifier_type: 1,
            is_visible: true,
            is_me: true,
        })
        .chain(members.iter().map(|member| RcsParticipantObservation {
            identity: (*member).into(),
            google_participant_id: format!("p-{member}"),
            identifier_type: 1,
            is_visible: true,
            is_me: false,
        }))
        .collect();
        RcsMappingObservation {
            google_conversation_id: GROUP_GOOGLE_ID.into(),
            google_candidate_count: 1,
            participants,
            conversation_type: RcsConversationType::Rcs,
            status: "eligible".into(),
            send_mode: RcsSendMode::Automatic,
            read_only: false,
            default_outgoing: true,
            selected_sim_id: "android-subscription-7".into(),
            selected_sim_own_identity: GROUP_SELF.into(),
            carrier_binding: NativeCarrierRouteBinding {
                carrier_route_id: "android-subscription-7".into(),
                android_subscription_id: 7,
                is_current_default_sms: true,
                own_number_raw: GROUP_SELF.into(),
                own_number_source: NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
                route_observed_at_ms: at,
                route_context_revision: 1,
                same_handset_evidence_id: "verified-handset".into(),
            },
            outgoing: sim_outgoing(),
            native_evidence: NativeRcsEvidence {
                lifetime: NativeRcsLifetime {
                    runtime_id: "runtime".into(),
                    run_generation: 1,
                    link_generation: 1,
                    session_generation: 1,
                    context_revision: 1,
                },
                lookup_id: "lookup".into(),
                lookup_complete: true,
                google_candidate_count: 1,
                settings_revision: 1,
                settings_provenance: NativeSettingsProvenance::CurrentEvent,
                settings_observed_at_ms: at,
                settings_stream_epoch: 1,
                settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
                current_settings_sims: vec![sim_outgoing()],
                settings_validated_at_ms: at,
                conversation_observed_at_ms: at,
            },
            identity_region: "US".into(),
            observed_at_ms: at,
            context_revision: 1,
            link_generation: 1,
            session_generation: 1,
            canonicalizer_revision: 1,
            mapping_revision: 1,
            link_state: RcsLinkState::Linked,
        }
    }

    /// A linked group with `GROUP_MEMBERS`, owned by this runtime's phone. Returns its conversation.
    /// The phone first sends to the members, as a group conversation exists before its link is
    /// proven; the candidate snapshot then links that conversation.
    async fn linked_group(runtime: &Runtime) -> (ConversationId, MessageId) {
        use peppy_client_core::RcsCapabilityState;
        let now = test_now_ms();
        let book = json!({
            "schema_version": 1,
            "book": {
                "id": "group-region", "owner_device_id": runtime.device_id().to_string(),
                "generation": "1", "state": "active", "region": "US"
            },
            "contacts": []
        });
        // Contacts, like the group roster, fail closed until the server can compact retained control.
        runtime
            .client()
            .set_server_compaction_state(true, true)
            .unwrap();
        runtime
            .client()
            .capture_contact_book(&book.to_string())
            .unwrap();
        runtime
            .client()
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
            .unwrap();
        runtime
            .client()
            .verify_rcs_mapping(&group_observation(&GROUP_MEMBERS, now), now)
            .unwrap();
        let setup = send_request(
            runtime,
            "send_message",
            json!({"recipients":GROUP_MEMBERS,"text":"before the link","idempotency_key":"group-setup","gateway_id":runtime.device_id().to_string(),"sim_id":"sim-1"}),
        );
        let queued = result_value(&call_tool(runtime, &setup).await.unwrap());
        let group =
            ConversationId(Uuid::parse_str(queued["conversation_id"].as_str().unwrap()).unwrap());
        let message = MessageId(Uuid::parse_str(queued["message_id"].as_str().unwrap()).unwrap());
        let report = runtime
            .client()
            .ingest_group_candidates(&group_snapshot(vec![group_entry(&GROUP_MEMBERS, now)]), now)
            .unwrap();
        assert_eq!(report.linked, 1, "{report:?}");
        (group, message)
    }

    fn assert_no_receipt(runtime: &Runtime, request: &McpWorkerCallRequest, arguments: &Value) {
        let key = arguments["idempotency_key"].as_str().unwrap();
        let hash = canonical_request_hash("send_message", arguments).unwrap();
        assert!(
            runtime
                .client()
                .lookup_mcp_command(request.grant_id, "send_message", key, &hash)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn withdrawn_linked_group_refuses_send_without_receipt_or_outbox() {
        let (_directory, runtime, server) = routing_fixture().await;
        let (group, _) = linked_group(&runtime).await;
        runtime
            .client()
            .ingest_group_candidates(&group_snapshot(Vec::new()), test_now_ms())
            .unwrap();
        let arguments = json!({"conversation_id":group,"recipients":GROUP_MEMBERS,"text":"hello","idempotency_key":"withdrawn"});
        let request = send_request(&runtime, "send_message", arguments.clone());
        let outbox = runtime.client().pending_outbox_count().unwrap();
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(tool_error_code(&result), "group_withdrawn");
        assert_no_receipt(&runtime, &request, &arguments);
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox);
        server.abort();
    }

    #[tokio::test]
    async fn one_recipient_send_into_linked_group_is_members_changed_without_receipt() {
        let (_directory, runtime, server) = routing_fixture().await;
        let (group, _) = linked_group(&runtime).await;
        let arguments = json!({"conversation_id":group,"recipients":[TEST_RECIPIENT],"text":"hello","idempotency_key":"one-of-two"});
        let request = send_request(&runtime, "send_message", arguments.clone());
        let outbox = runtime.client().pending_outbox_count().unwrap();
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(tool_error_code(&result), "group_members_changed");
        assert_no_receipt(&runtime, &request, &arguments);
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox);
        server.abort();
    }

    #[tokio::test]
    async fn explicit_non_owner_gateway_for_linked_group_is_invalid_route_without_receipt() {
        let (_directory, runtime, server) = routing_fixture().await;
        let (group, _) = linked_group(&runtime).await;
        let arguments = json!({"conversation_id":group,"recipients":GROUP_MEMBERS,"text":"hello","idempotency_key":"other-phone","gateway_id":Uuid::new_v4(),"sim_id":"sim-1"});
        let request = send_request(&runtime, "send_message", arguments.clone());
        let outbox = runtime.client().pending_outbox_count().unwrap();
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(tool_error_code(&result), "invalid_route");
        assert_no_receipt(&runtime, &request, &arguments);
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox);
        server.abort();
    }

    #[tokio::test]
    async fn multi_phone_send_without_gateway_routes_linked_group_to_its_owner() {
        let (_directory, runtime, server) = routing_fixture_with_phones(vec![Uuid::new_v4()]).await;
        let (group, _) = linked_group(&runtime).await;
        let arguments = json!({"conversation_id":group,"recipients":GROUP_MEMBERS,"text":"hello group","idempotency_key":"owner-route"});
        let request = send_request(&runtime, "send_message", arguments.clone());
        let outbox = runtime.client().pending_outbox_count().unwrap();
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_ne!(result["isError"], true, "{result}");
        let queued: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(queued["status"], "queued");
        assert_eq!(queued["conversation_id"], json!(group));
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox + 1);
        // The receipt is the durable proof the owner's command was queued under this key.
        let replay = result_value(&call_tool(&runtime, &request).await.unwrap());
        assert_eq!(replay, queued);
        server.abort();
    }

    // Core refuses a reply to a linked group message before any group route is checked, so a
    // reaction reports `invalid_arguments` and writes nothing, live, withdrawn, or on another phone.
    #[tokio::test]
    async fn reactions_into_linked_group_are_refused_before_queueing() {
        let (_directory, runtime, server) = routing_fixture().await;
        let (group, message) = linked_group(&runtime).await;
        let reaction = |key: &str, extra: Value| {
            let mut arguments = json!({"conversation_id":group,"target_message_id":message,"text":"ok","idempotency_key":key});
            arguments
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            arguments
        };
        let other_phone = reaction(
            "reaction-other-phone",
            json!({"gateway_id":Uuid::new_v4(),"sim_id":"sim-1"}),
        );
        let request = send_request(&runtime, "send_reaction_text", other_phone.clone());
        let outbox = runtime.client().pending_outbox_count().unwrap();
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(tool_error_code(&result), "invalid_arguments");
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox);

        runtime
            .client()
            .ingest_group_candidates(&group_snapshot(Vec::new()), test_now_ms())
            .unwrap();
        let outbox = runtime.client().pending_outbox_count().unwrap();
        let withdrawn = reaction("reaction-withdrawn", json!({}));
        let request = send_request(&runtime, "send_reaction_text", withdrawn);
        let result = call_tool(&runtime, &request).await.unwrap();
        assert_eq!(tool_error_code(&result), "invalid_arguments");
        assert_eq!(runtime.client().pending_outbox_count().unwrap(), outbox);
        server.abort();
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(width, height)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    #[tokio::test]
    async fn attachment_output_and_inline_input_share_decoder_and_resource_limits() {
        let valid = png(1, 1);
        assert!(attachment_result(&valid).await.is_ok());
        for bytes in [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            png(4097, 1),
            vec![0; MAX_ATTACHMENT_BYTES as usize + 1],
        ] {
            assert!(attachment_result(&bytes).await.is_err());
            assert!(
                decode_inline_image(&format!(
                    "data:image/png;base64,{}",
                    STANDARD.encode(&bytes)
                ))
                .await
                .is_err()
            );
        }
        assert!(attachment_result(&png(1024, 1024)).await.is_ok());
        assert!(attachment_result(&png(1280, 720)).await.is_ok());
    }

    #[tokio::test]
    async fn oversized_attachment_is_rejected_before_opening_ciphertext() {
        use peppy_client_core::{ClientConfig, DatabaseKey, DeviceId, VaultId};
        use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};

        let dir = tempfile::tempdir().unwrap();
        let vault_id = VaultId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("tools.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let phrase = "mcp commands test phrase";
        let root = derive_root_key(phrase, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();

        let source = dir.path().join("oversized.png");
        fs::write(&source, vec![0; 32 * 1024 * 1024]).unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "oversized.png")
            .unwrap();
        let ciphertext = dir
            .path()
            .join("tools.db.media/cipher")
            .join(format!("{}.ppss", attachment.attachment_id));
        fs::remove_file(ciphertext).unwrap();

        assert_eq!(
            get_attachment(&client, &json!({"attachment_id": attachment.attachment_id}))
                .await
                .unwrap_err()
                .0,
            "unsupported_attachment"
        );
    }

    #[test]
    fn core_errors_preserve_argument_and_idempotency_failures() {
        assert_eq!(
            core_error(peppy_client_core::Error::InvalidRequest("request")),
            ("invalid_arguments", "The supplied arguments are invalid.")
        );
        assert_eq!(
            core_error(peppy_client_core::Error::Conflict),
            (
                "idempotency_conflict",
                "The idempotency key was reused with different input."
            )
        );
        assert_eq!(
            core_error(peppy_client_core::Error::NotFound),
            ("not_found", "The requested local item is unavailable.")
        );
    }

    #[test]
    fn send_state_and_transport_spellings_are_pinned_to_current_output() {
        use peppy_client_core::Transport;

        let send_state_expectations = [
            (SendState::QueuedLocal, "queuedlocal"),
            (SendState::AcceptedServer, "acceptedserver"),
            (SendState::PersistedGateway, "persistedgateway"),
            (SendState::AttemptRecorded, "attemptrecorded"),
            (SendState::SubmittedToOs, "submittedtoos"),
            (SendState::Sent, "sent"),
            (SendState::Delivered, "delivered"),
            (SendState::FailedBeforeSubmission, "failedbeforesubmission"),
            (SendState::FailedConfirmed, "failedconfirmed"),
            (SendState::OutcomeUnknown, "outcomeunknown"),
        ];
        for (state, expected) in send_state_expectations {
            assert_eq!(send_state_label(state), expected);
        }

        // Transport output is pinned here only; its inline codec is out of scope for R09.
        let transport_expectations = [
            (Transport::Sms, "sms"),
            (Transport::Mms, "mms"),
            (Transport::Rcs, "rcs"),
        ];
        for (transport, expected) in transport_expectations {
            assert_eq!(format!("{:?}", transport).to_lowercase(), expected);
        }
    }

    #[test]
    fn canonical_hash_and_replay_ignore_transport_reclassification() {
        use peppy_client_core::{
            ClientConfig, DatabaseKey, DeviceId, IncomingMms, Transport, VaultId,
        };
        use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};

        let dir = tempfile::tempdir().unwrap();
        let vault_id = VaultId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("tools.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let phrase = "mcp commands test phrase";
        let root = derive_root_key(phrase, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();

        let conversation_id = ConversationId::new();
        let args = json!({
            "conversation_id": conversation_id.to_string(),
            "recipients": ["15551234567"],
            "text": "reply",
            "idempotency_key": "key",
        });
        let request_hash = canonical_request_hash("send_message", &args).unwrap();
        let command = McpCommand {
            grant_id: Uuid::new_v4(),
            tool: "send_message".into(),
            idempotency_key: "key".into(),
            conversation_id,
            recipients: vec!["15551234567".into()],
            body: "reply".into(),
            attachment_ids: Vec::new(),
            route: GatewayRoute::Carrier {
                gateway_device_id: DeviceId::new(),
                subscription_id: "sim-1".into(),
            },
            expected_transport: Transport::Sms,
            request_hash: request_hash.clone(),
        };
        let first = client.queue_mcp_command(command.clone()).unwrap();
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: Some(conversation_id),
                sender_address: "15551234567".into(),
                body: "picture message".into(),
                provider_message_id: Some("mms-1".into()),
                imported: false,
                attachment_ids: Vec::new(),
                recipients: vec!["15551234567".into()],
                subject: None,
            })
            .unwrap();

        assert_eq!(
            client.mcp_send_transport(&command.recipients, &command.body, &[]),
            Transport::Sms
        );
        assert_eq!(client.queue_mcp_command(command).unwrap(), first);
    }

    #[test]
    fn message_pages_stay_within_the_outer_escaped_tool_envelope_and_continue() {
        use peppy_client_core::{ClientConfig, DatabaseKey, DeviceId, Transport, VaultId};
        use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};

        let dir = tempfile::tempdir().unwrap();
        let vault_id = VaultId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("tools.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("mcp commands test phrase", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        client
            .unlock(&profile, &header, "mcp commands test phrase")
            .unwrap();

        let conversation_id = ConversationId::new();
        for index in 0..100 {
            client
                .queue_mcp_command(McpCommand {
                    grant_id: Uuid::new_v4(),
                    tool: "send_message".into(),
                    idempotency_key: format!("page-{index}"),
                    conversation_id,
                    recipients: vec!["15551234567".into()],
                    body: "\"\\\n".repeat(16 * 1024),
                    attachment_ids: Vec::new(),
                    route: GatewayRoute::Carrier {
                        gateway_device_id: DeviceId::new(),
                        subscription_id: "sim-1".into(),
                    },
                    // A text this long exceeds what SMS parts hold.
                    expected_transport: Transport::Mms,
                    request_hash: vec![index as u8; 32],
                })
                .unwrap();
        }

        let expected: Vec<_> = client
            .messages_page(conversation_id, None, MAX_MESSAGES)
            .unwrap()
            .messages
            .into_iter()
            .map(|message| json!(message.payload.record.message_id))
            .collect();
        let mut before: Option<Value> = None;
        let mut pages = Vec::new();
        loop {
            let mut args = json!({"conversation_id":conversation_id,"limit":MAX_MESSAGES});
            if let Some(before) = &before {
                args["before"] = before.clone();
            }
            let page = get_messages(&client, &args).unwrap();
            assert!(serialized_success_len(&page) <= MAX_TOOL_RESULT_BYTES);
            let ids: Vec<_> = page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["message_id"].clone())
                .collect();
            if !page["has_more"].as_bool().unwrap() {
                pages.push(ids);
                break;
            }
            before = ids.first().cloned();
            pages.push(ids);
        }
        pages.reverse();
        assert_eq!(pages.into_iter().flatten().collect::<Vec<_>>(), expected);
    }

    #[tokio::test]
    async fn message_attachment_references_are_discoverable_and_fetchable() {
        use peppy_client_core::{ClientConfig, DatabaseKey, DeviceId, VaultId};
        use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};
        let dir = tempfile::tempdir().unwrap();
        let vault_id = VaultId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("tools.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let phrase = "mcp commands test phrase";
        let root = derive_root_key(phrase, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();
        let path = dir.path().join("image.png");
        fs::write(&path, png(1, 1)).unwrap();
        let attachment = client
            .prepare_attachment(&path, "image/png", "image.png")
            .unwrap();
        let conversation_id = ConversationId::new();
        client
            .queue_mcp_command(McpCommand {
                grant_id: Uuid::new_v4(),
                tool: "send_image".into(),
                idempotency_key: "image".into(),
                conversation_id,
                recipients: vec!["15551234567".into()],
                body: "image".into(),
                attachment_ids: vec![attachment.attachment_id],
                route: GatewayRoute::Carrier {
                    gateway_device_id: DeviceId::new(),
                    subscription_id: "sim-1".into(),
                },
                expected_transport: peppy_client_core::Transport::Mms,
                request_hash: vec![1; 32],
            })
            .unwrap();
        let messages = get_messages(&client, &json!({"conversation_id":conversation_id})).unwrap();
        let descriptor = &messages["messages"][0]["attachments"][0];
        assert_eq!(descriptor["attachment_id"], json!(attachment.attachment_id));
        assert_eq!(descriptor["mime"], "image/png");
        assert_eq!(descriptor["name"], "image.png");
        assert_eq!(descriptor["size"], attachment.plaintext_bytes);
        assert!(
            get_attachment(
                &client,
                &json!({"attachment_id":descriptor["attachment_id"]})
            )
            .await
            .is_ok()
        );
        assert_eq!(
            attachment_descriptors(&client, std::iter::repeat(attachment.attachment_id)).len(),
            MAX_ATTACHMENT_DESCRIPTORS
        );
        fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let truncated = client
            .prepare_attachment(&path, "image/png", "bad.png")
            .unwrap();
        assert!(
            get_attachment(&client, &json!({"attachment_id":truncated.attachment_id}))
                .await
                .is_err()
        );
    }
}
