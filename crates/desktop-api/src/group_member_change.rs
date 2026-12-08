//! Desktop adapters for group membership requests.
use crate::compose::ComposeError;
use peppy_client_core::{Client, ConversationId, GroupMemberChangeAction};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMemberChangeInput {
    pub conversation_id: String,
    pub action: String,
    pub member: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMemberChangeResultView {
    pub accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn invalid_request() -> ComposeError {
    ComposeError::Ui {
        code: "invalid-request",
        message: "The group member change request is invalid.".into(),
    }
}

pub fn request_group_member_change(
    client: &Client,
    input: &GroupMemberChangeInput,
) -> Result<GroupMemberChangeResultView, ComposeError> {
    let conversation =
        ConversationId::from_str(&input.conversation_id).map_err(|_| invalid_request())?;
    let action = GroupMemberChangeAction::from_wire(&input.action).ok_or_else(invalid_request)?;
    let result = client
        .request_group_member_change(conversation, action, &input.member)
        .map_err(ComposeError::Core)?;
    Ok(GroupMemberChangeResultView {
        accepted: result.request_id.is_some(),
        request_id: result.request_id.map(|id| id.to_string()),
        reason: result.refusal.map(|reason| reason.as_wire().to_owned()),
    })
}

pub fn dismiss_group_member_change(client: &Client, request_id: &str) -> Result<(), ComposeError> {
    let id = request_id.parse().map_err(|_| invalid_request())?;
    client
        .dismiss_group_member_change(id)
        .map_err(ComposeError::Core)
}
