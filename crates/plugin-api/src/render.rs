use crate::{PluginMessage, SurfaceRef, UiEvent, UiTree};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Light,
    Dark,
}

/// The `ctx` argument of `render` and `action`. `message` is set only for a message action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderContext {
    pub surface: SurfaceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<PluginMessage>,
    pub locale: String,
    pub theme: Theme,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum NoticeTone {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub enum AttachMediaType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
}

/// What a plugin handler returned. `insert` and `attach` apply only to composer actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum ActionResult {
    None {},
    #[serde(rename_all = "camelCase")]
    Render {
        tree: UiTree,
    },
    #[serde(rename_all = "camelCase")]
    Insert {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Attach {
        name: String,
        media_type: AttachMediaType,
        bytes_base64: String,
    },
    #[serde(rename_all = "camelCase")]
    Notice {
        tone: NoticeTone,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Copy {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Open {
        conversation_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Timeout,
    Memory,
    Trap,
    TooManyTimeouts,
    InvalidOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginErrorCode {
    NotFound,
    NotEnabled,
    InvalidRequest,
    InvalidOutput,
    PermissionDenied,
    Unavailable,
    Locked,
    HandlerMissing,
    HandlerThrew,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSurfaceRequest {
    pub plugin_id: String,
    pub surface: SurfaceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_id: Option<String>,
    /// Renderer's `navigator.language` (1..=35 characters of `[A-Za-z0-9-]`).
    pub locale: String,
    /// Renderer's resolved theme.
    pub theme: Theme,
}

/// `PluginSurfaceRequest` plus an optional event. A message action `run` carries no event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginActionRequest {
    pub plugin_id: String,
    pub surface: SurfaceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub event: Option<UiEvent>,
    /// Renderer's `navigator.language` (1..=35 characters of `[A-Za-z0-9-]`).
    pub locale: String,
    /// Renderer's resolved theme.
    pub theme: Theme,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "status")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum PluginRenderResult {
    #[serde(rename_all = "camelCase")]
    Ok { tree: UiTree },
    #[serde(rename_all = "camelCase")]
    Stopped { reason: StopReason },
    #[serde(rename_all = "camelCase")]
    Error {
        code: PluginErrorCode,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "status")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum PluginActionResult {
    #[serde(rename_all = "camelCase")]
    Ok { result: ActionResult },
    #[serde(rename_all = "camelCase")]
    Stopped { reason: StopReason },
    #[serde(rename_all = "camelCase")]
    Error {
        code: PluginErrorCode,
        message: String,
    },
}
