//! Desktop adapters for shared group renames and personal conversation nicknames.
use crate::compose::ComposeError;
use peppy_client_core::{Client, ConversationId};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupNameChangeInput {
    pub conversation_id: String,
    pub name: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupNameChangeResultView {
    pub accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn invalid_request() -> ComposeError {
    ComposeError::Ui {
        code: "invalid-request",
        message: "The group name change request is invalid.".into(),
    }
}

pub fn request_group_name_change(
    client: &Client,
    input: &GroupNameChangeInput,
) -> Result<GroupNameChangeResultView, ComposeError> {
    let conversation =
        ConversationId::from_str(&input.conversation_id).map_err(|_| invalid_request())?;
    let result = client
        .request_group_name_change(conversation, &input.name)
        .map_err(ComposeError::Core)?;
    Ok(GroupNameChangeResultView {
        accepted: result.request_id.is_some(),
        request_id: result.request_id.map(|id| id.to_string()),
        reason: result.refusal.map(|reason| reason.as_wire().to_owned()),
    })
}

pub fn dismiss_group_name_change(client: &Client, request_id: &str) -> Result<(), ComposeError> {
    let id = request_id.parse().map_err(|_| invalid_request())?;
    client
        .dismiss_group_name_change(id)
        .map_err(ComposeError::Core)
}

/// Sets or, with `None`, clears this user's personal nickname for a conversation.
pub fn set_conversation_nickname(
    client: &Client,
    conversation_id: &str,
    nickname: Option<String>,
) -> Result<(), ComposeError> {
    let conversation = ConversationId::from_str(conversation_id).map_err(|_| invalid_request())?;
    client
        .set_conversation_nickname(conversation, nickname)
        .map_err(ComposeError::Core)
}
