//! Rust side of the Rust↔Go socket contract (spec §5.2.1): length-prefixed framing, strict
//! envelopes, and bounded bodies. Both peers apply the same rules inbound and outbound.
//!
//! This module is the codec only. Peer-credential checks, deadlines on partial reads, the
//! per-connection boot token, and reply matching belong to the socket layer.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use peppy_hosted_api::connectors::{ConnectorAccountState, LoginStep};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value, value::RawValue};
use uuid::Uuid;

/// Protocol version carried in every envelope as `v`.
pub const PROTOCOL_VERSION: u8 = 1;
/// Largest frame body, excluding the 4-byte length prefix.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Largest decoded media chunk.
pub const MEDIA_CHUNK_MAX_BYTES: usize = 512 * 1024;
/// Base64 characters that can carry at most `MEDIA_CHUNK_MAX_BYTES` decoded bytes.
pub const MEDIA_CHUNK_BASE64_MAX_CHARS: usize = MEDIA_CHUNK_MAX_BYTES.div_ceil(3) * 4;
/// Largest media object a fetch may request.
pub const MEDIA_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Longest outbound text body, in characters.
pub const SEND_TEXT_MAX_CHARS: usize = 4096;
/// Most networks a hello or hello_ok may list.
pub const NETWORKS_MAX: usize = 16;
/// Most fields in one login input or user-input step.
pub const LOGIN_FIELDS_MAX: usize = 8;
/// Longest value of one login input field, in characters.
pub const LOGIN_FIELD_VALUE_MAX_CHARS: usize = 256;
/// Largest serialized event payload.
pub const EVENT_PAYLOAD_MAX_BYTES: usize = 512 * 1024;
/// Active logins the socket layer may hold open at once.
pub const MAX_ACTIVE_LOGINS: usize = 2;
/// Media fetches the socket layer may hold open at once.
pub const MAX_MEDIA_FETCHES: usize = 4;
/// Callbacks queued while the socket layer waits for the core.
pub const MAX_QUEUED_CALLBACKS: usize = 256;
/// Replay identifiers remembered for duplicate-frame detection.
pub const MAX_REPLAY_IDS: usize = 4096;

/// Why a frame was refused. Every variant is terminal for the frame, and a malformed frame
/// closes the connection.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame length {0} is outside 1 byte to 1 MiB")]
    BadLength(usize),
    #[error("frame is not strict UTF-8 JSON")]
    Malformed,
    #[error("envelope rejected: {0}")]
    Envelope(&'static str),
    #[error("unsupported frame type")]
    Unsupported { id: Uuid },
    #[error("body rejected: {0}")]
    Invalid(&'static str),
    #[error("socket i/o failed")]
    Io(#[from] std::io::Error),
}

/// One frame: the envelope identifiers plus a typed body.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: Uuid,
    pub reply_to: Option<Uuid>,
    pub body: Body,
}

/// Every §5.2.1 body. The variant determines the wire `type`.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Hello(Hello),
    HelloOk(HelloOk),
    LoginStart(LoginStart),
    LoginInput(LoginInput),
    LoginCancel(LoginCancel),
    LoginStep(LoginStepFrame),
    AccountState(AccountState),
    Event(Event),
    Ack(Ack),
    MediaFetch(MediaFetch),
    MediaChunk(MediaChunk),
    MediaError(MediaError),
    MediaCancel(MediaCancel),
    Send(Send),
    SendResult(SendResult),
    Logout(Logout),
    Pause(Empty),
    Resume(Empty),
    Error(ErrorBody),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hello {
    pub token: String,
    pub store_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub networks: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "wire_opt_u64"
    )]
    pub acked_through: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HelloOk {
    pub bridge_version: String,
    pub networks: Vec<NetworkDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkDescriptor {
    pub id: String,
    pub name: String,
    pub login_flows: Vec<LoginFlow>,
    pub send_supported: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginFlow {
    pub id: String,
    pub label: String,
    pub kind: LoginFlowKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginFlowKind {
    Qr,
    Code,
    Input,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginStart {
    #[serde(with = "wire_uuid")]
    pub login_id: Uuid,
    pub network: String,
    pub flow: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginInput {
    #[serde(with = "wire_uuid")]
    pub login_id: Uuid,
    pub fields: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginCancel {
    #[serde(with = "wire_uuid")]
    pub login_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginStepFrame {
    #[serde(with = "wire_uuid")]
    pub login_id: Uuid,
    pub step_seq: u32,
    pub step: LoginStep,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountState {
    pub network: String,
    pub account_id: String,
    pub state: ConnectorAccountState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Message,
    MessageUpdate,
    Reactions,
    Read,
    Conversation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Event {
    #[serde(with = "wire_u64")]
    pub seq: u64,
    pub network: String,
    pub account_id: String,
    pub kind: EventKind,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Ack {
    #[serde(with = "wire_u64")]
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaFetch {
    #[serde(with = "wire_uuid")]
    pub fetch_id: Uuid,
    pub network: String,
    pub account_id: String,
    pub media_ref: String,
    pub max_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaChunk {
    #[serde(with = "wire_uuid")]
    pub fetch_id: Uuid,
    pub offset: u64,
    pub data_base64: String,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaError {
    #[serde(with = "wire_uuid")]
    pub fetch_id: Uuid,
    pub code: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaCancel {
    #[serde(with = "wire_uuid")]
    pub fetch_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Send {
    #[serde(with = "wire_uuid")]
    pub request_id: Uuid,
    pub network: String,
    pub account_id: String,
    pub conversation_ref: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_ref: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendOutcome {
    Sent,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendResult {
    #[serde(with = "wire_uuid")]
    pub request_id: Uuid,
    pub outcome: SendOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Logout {
    pub network: String,
    pub account_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

/// The empty body of `pause`, `resume`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// Envelope as it appears on the wire. `id` and `replyTo` stay strings until checked.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    v: u8,
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    body: Value,
}

/// Parses JSON and rejects duplicate object keys at every depth. A plain `Value` would keep the
/// last duplicate silently.
struct StrictJson(Value);

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(StrictJsonVisitor)
            .map(StrictJson)
    }
}

struct StrictJsonVisitor;

impl<'de> de::Visitor<'de> for StrictJsonVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("strict JSON")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(StrictJson(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom("duplicate object key"));
            }
            let StrictJson(value) = map.next_value()?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

/// Reads the length prefix and returns the body length. Zero and oversize lengths are refused
/// before any body buffer is allocated.
fn frame_body_len(header: [u8; 4]) -> Result<usize, FrameError> {
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(FrameError::BadLength(length));
    }
    Ok(length)
}

/// Decodes one frame body (the JSON after the length prefix).
pub fn decode(bytes: &[u8]) -> Result<Frame, FrameError> {
    if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::BadLength(bytes.len()));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| FrameError::Malformed)?;
    let StrictJson(root) = serde_json::from_str(text).map_err(|_| FrameError::Malformed)?;
    // Serde reads a JSON array into a struct by position, so the envelope must be an object.
    if !root.is_object() {
        return Err(FrameError::Envelope("envelope must be an object"));
    }
    let envelope: Envelope =
        serde_json::from_value(root).map_err(|_| FrameError::Envelope("fields"))?;
    if envelope.v != PROTOCOL_VERSION {
        return Err(FrameError::Envelope("version"));
    }
    let id = canonical_uuid(&envelope.id).ok_or(FrameError::Envelope("id"))?;
    let reply_to = envelope
        .reply_to
        .as_deref()
        .map(|value| canonical_uuid(value).ok_or(FrameError::Envelope("replyTo")))
        .transpose()?;
    let body = decode_body(&envelope.kind, envelope.body, id)?;
    body.validate()?;
    if matches!(body, Body::Event(_)) && event_payload_wire_len(text)? > EVENT_PAYLOAD_MAX_BYTES {
        return Err(FrameError::Invalid("event payload size"));
    }
    Ok(Frame { id, reply_to, body })
}

/// Measures the `payload` value exactly as it appears on the wire: escapes and whitespace
/// included, nothing reserialized.
fn event_payload_wire_len(text: &str) -> Result<usize, FrameError> {
    #[derive(Deserialize)]
    struct RawEnvelope<'a> {
        #[serde(borrow)]
        body: &'a RawValue,
    }
    #[derive(Deserialize)]
    struct RawEventBody<'a> {
        #[serde(borrow)]
        payload: &'a RawValue,
    }
    let envelope: RawEnvelope = serde_json::from_str(text).map_err(|_| FrameError::Malformed)?;
    let body: RawEventBody =
        serde_json::from_str(envelope.body.get()).map_err(|_| FrameError::Invalid("event body"))?;
    Ok(body.payload.get().len())
}

/// Encodes a frame as a 4-byte big-endian length followed by its JSON body. The bytes are
/// checked with `decode`, so an outbound frame meets exactly the rules an inbound one does.
pub fn encode(frame: &Frame) -> Result<Vec<u8>, FrameError> {
    let envelope = Envelope {
        v: PROTOCOL_VERSION,
        id: frame.id.hyphenated().to_string(),
        reply_to: frame.reply_to.map(|id| id.hyphenated().to_string()),
        kind: frame.body.wire_type().to_owned(),
        body: frame.body.to_value()?,
    };
    let json = serde_json::to_vec(&envelope).map_err(|_| FrameError::Malformed)?;
    decode(&json)?;
    let length = u32::try_from(json.len()).map_err(|_| FrameError::BadLength(json.len()))?;
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

/// Reads one length-prefixed frame. The length is checked before the body buffer is allocated.
pub fn read_frame(reader: &mut impl Read) -> Result<Frame, FrameError> {
    let mut header = [0_u8; 4];
    reader.read_exact(&mut header)?;
    let length = frame_body_len(header)?;
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body)?;
    decode(&body)
}

/// Writes one length-prefixed frame.
pub fn write_frame(writer: &mut impl Write, frame: &Frame) -> Result<(), FrameError> {
    let bytes = encode(frame)?;
    writer.write_all(&bytes)?;
    Ok(())
}

fn decode_body(kind: &str, body: Value, id: Uuid) -> Result<Body, FrameError> {
    fn typed<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, FrameError> {
        serde_json::from_value(body).map_err(|_| FrameError::Invalid("body shape"))
    }
    // The body is an object before its type is read, so a non-object body with an unknown type
    // is malformed rather than unsupported.
    if !body.is_object() {
        return Err(FrameError::Envelope("body must be an object"));
    }
    check_nested_objects(kind, &body)?;
    Ok(match kind {
        "hello" => Body::Hello(typed(body)?),
        "hello_ok" => Body::HelloOk(typed(body)?),
        "login_start" => Body::LoginStart(typed(body)?),
        "login_input" => Body::LoginInput(typed(body)?),
        "login_cancel" => Body::LoginCancel(typed(body)?),
        "login_step" => {
            check_login_step_keys(&body)?;
            Body::LoginStep(typed(body)?)
        }
        "account_state" => Body::AccountState(typed(body)?),
        "event" => Body::Event(typed(body)?),
        "ack" => Body::Ack(typed(body)?),
        "media_fetch" => Body::MediaFetch(typed(body)?),
        "media_chunk" => Body::MediaChunk(typed(body)?),
        "media_error" => Body::MediaError(typed(body)?),
        "media_cancel" => Body::MediaCancel(typed(body)?),
        "send" => Body::Send(typed(body)?),
        "send_result" => Body::SendResult(typed(body)?),
        "logout" => Body::Logout(typed(body)?),
        "pause" => Body::Pause(typed(body)?),
        "resume" => Body::Resume(typed(body)?),
        "error" => Body::Error(typed(body)?),
        _ => return Err(FrameError::Unsupported { id }),
    })
}

/// Serde reads a JSON array into a struct by position. Every struct-typed element nested in a
/// body must therefore be an object, checked before typed decoding. Go's shape checker applies
/// the same rule.
fn check_nested_objects(kind: &str, body: &Value) -> Result<(), FrameError> {
    match kind {
        "hello_ok" => {
            require_object_items(body.get("networks"))?;
            for network in body
                .get("networks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                require_object_items(network.get("loginFlows"))?;
            }
        }
        "login_step" => {
            if let Some(step) = body.get("step") {
                require_object_items(step.get("fields"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Requires every item of an array to be an object. A missing field or a non-array is left to
/// typed decoding, which reports it.
fn require_object_items(value: Option<&Value>) -> Result<(), FrameError> {
    match value.and_then(Value::as_array) {
        Some(items) if items.iter().any(|item| !item.is_object()) => {
            Err(FrameError::Invalid("nested value must be an object"))
        }
        _ => Ok(()),
    }
}

/// Serde does not reject extra keys on unit variants of a tagged enum, so the exact-key rule is
/// checked here for every login step variant. Go applies the same table.
fn check_login_step_keys(body: &Value) -> Result<(), FrameError> {
    let step = body
        .get("step")
        .and_then(Value::as_object)
        .ok_or(FrameError::Invalid("step must be an object"))?;
    let kind = step
        .get("type")
        .and_then(Value::as_str)
        .ok_or(FrameError::Invalid("step type"))?;
    let allowed: &[&str] = match kind {
        "display_qr" => &["type", "data", "expiresAt"],
        "display_code" => &["type", "code", "expiresAt"],
        "user_input" => &["type", "fields", "submitLabel"],
        "wait" => &["type", "message"],
        "complete" => &["type", "accountId", "displayName"],
        "failed" => &["type", "code", "message"],
        "cancelled" => &["type"],
        _ => return Err(FrameError::Invalid("unknown login step")),
    };
    if step.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(FrameError::Invalid("login step key"))
    }
}

impl Body {
    /// Wire `type` string for this body.
    fn wire_type(&self) -> &'static str {
        match self {
            Self::Hello(_) => "hello",
            Self::HelloOk(_) => "hello_ok",
            Self::LoginStart(_) => "login_start",
            Self::LoginInput(_) => "login_input",
            Self::LoginCancel(_) => "login_cancel",
            Self::LoginStep(_) => "login_step",
            Self::AccountState(_) => "account_state",
            Self::Event(_) => "event",
            Self::Ack(_) => "ack",
            Self::MediaFetch(_) => "media_fetch",
            Self::MediaChunk(_) => "media_chunk",
            Self::MediaError(_) => "media_error",
            Self::MediaCancel(_) => "media_cancel",
            Self::Send(_) => "send",
            Self::SendResult(_) => "send_result",
            Self::Logout(_) => "logout",
            Self::Pause(_) => "pause",
            Self::Resume(_) => "resume",
            Self::Error(_) => "error",
        }
    }

    fn to_value(&self) -> Result<Value, FrameError> {
        let value = match self {
            Self::Hello(body) => serde_json::to_value(body),
            Self::HelloOk(body) => serde_json::to_value(body),
            Self::LoginStart(body) => serde_json::to_value(body),
            Self::LoginInput(body) => serde_json::to_value(body),
            Self::LoginCancel(body) => serde_json::to_value(body),
            Self::LoginStep(body) => serde_json::to_value(body),
            Self::AccountState(body) => serde_json::to_value(body),
            Self::Event(body) => serde_json::to_value(body),
            Self::Ack(body) => serde_json::to_value(body),
            Self::MediaFetch(body) => serde_json::to_value(body),
            Self::MediaChunk(body) => serde_json::to_value(body),
            Self::MediaError(body) => serde_json::to_value(body),
            Self::MediaCancel(body) => serde_json::to_value(body),
            Self::Send(body) => serde_json::to_value(body),
            Self::SendResult(body) => serde_json::to_value(body),
            Self::Logout(body) => serde_json::to_value(body),
            Self::Pause(body) | Self::Resume(body) => serde_json::to_value(body),
            Self::Error(body) => serde_json::to_value(body),
        };
        value.map_err(|_| FrameError::Malformed)
    }

    /// Checks every bound of this body. Decode and encode both run it.
    fn validate(&self) -> Result<(), FrameError> {
        match self {
            Self::Hello(body) => {
                exact_base64(&body.token, 32)?;
                exact_base64(&body.store_key, 32)?;
                if let Some(networks) = &body.networks {
                    validate_network_list(networks)?;
                }
                Ok(())
            }
            Self::HelloOk(body) => {
                text(&body.bridge_version, 1, 32)?;
                if body.networks.len() > NETWORKS_MAX {
                    return Err(FrameError::Invalid("networks"));
                }
                for network in &body.networks {
                    validate_network_id(&network.id)?;
                    text(&network.name, 1, 64)?;
                    if network.login_flows.len() > 8 {
                        return Err(FrameError::Invalid("login flows"));
                    }
                    for flow in &network.login_flows {
                        snake_id(&flow.id, 32)?;
                        text(&flow.label, 1, 64)?;
                    }
                }
                Ok(())
            }
            Self::LoginStart(body) => {
                validate_network_id(&body.network)?;
                snake_id(&body.flow, 32)
            }
            Self::LoginInput(body) => {
                if body.fields.is_empty() || body.fields.len() > LOGIN_FIELDS_MAX {
                    return Err(FrameError::Invalid("login fields"));
                }
                for (key, value) in &body.fields {
                    snake_id(key, 32)?;
                    text(value, 0, LOGIN_FIELD_VALUE_MAX_CHARS)?;
                }
                Ok(())
            }
            Self::LoginCancel(_) => Ok(()),
            Self::LoginStep(body) => validate_login_step(&body.step),
            Self::AccountState(body) => {
                validate_network_id(&body.network)?;
                text(&body.account_id, 1, 128)?;
                optional_text(body.display_name.as_deref(), 1, 128)
            }
            Self::Event(body) => {
                validate_network_id(&body.network)?;
                text(&body.account_id, 1, 128)?;
                // The size is measured on the wire bytes in `decode`, not here.
                if !body.payload.is_object() {
                    return Err(FrameError::Invalid("event payload"));
                }
                Ok(())
            }
            Self::Ack(_) => Ok(()),
            Self::MediaFetch(body) => {
                validate_network_id(&body.network)?;
                text(&body.account_id, 1, 128)?;
                text(&body.media_ref, 1, 512)?;
                if body.max_bytes == 0 || body.max_bytes > MEDIA_MAX_BYTES {
                    return Err(FrameError::Invalid("max bytes"));
                }
                Ok(())
            }
            Self::MediaChunk(body) => {
                if body.offset > MEDIA_MAX_BYTES {
                    return Err(FrameError::Invalid("media offset"));
                }
                if body.data_base64.len() > MEDIA_CHUNK_BASE64_MAX_CHARS {
                    return Err(FrameError::Invalid("media chunk size"));
                }
                let bytes = decode_media_chunk(&body.data_base64)
                    .map_err(|_| FrameError::Invalid("media chunk base64"))?;
                if bytes.len() > MEDIA_CHUNK_MAX_BYTES
                    || bytes.len() as u64 > MEDIA_MAX_BYTES - body.offset
                {
                    return Err(FrameError::Invalid("media chunk size"));
                }
                Ok(())
            }
            Self::MediaError(body) => snake_id(&body.code, 64),
            Self::MediaCancel(_) => Ok(()),
            Self::Send(body) => {
                validate_network_id(&body.network)?;
                text(&body.account_id, 1, 128)?;
                text(&body.conversation_ref, 1, 256)?;
                text(&body.text, 1, SEND_TEXT_MAX_CHARS)?;
                optional_text(body.reply_to_ref.as_deref(), 1, 256)
            }
            Self::SendResult(body) => {
                optional_text(body.remote_id.as_deref(), 1, 256)?;
                match body.error_code.as_deref() {
                    Some(code) => snake_id(code, 64),
                    None => Ok(()),
                }
            }
            Self::Logout(body) => {
                validate_network_id(&body.network)?;
                text(&body.account_id, 1, 128)
            }
            Self::Pause(_) | Self::Resume(_) => Ok(()),
            Self::Error(body) => {
                snake_id(&body.code, 64)?;
                text(&body.message, 0, 512)
            }
        }
    }
}

pub(crate) fn decode_media_chunk(
    encoded: &str,
) -> Result<zeroize::Zeroizing<Vec<u8>>, base64::DecodeSliceError> {
    let mut decoded = zeroize::Zeroizing::new(vec![0; base64::decoded_len_estimate(encoded.len())]);
    let written = STANDARD.decode_slice(encoded, &mut decoded)?;
    decoded.truncate(written);
    Ok(decoded)
}

fn validate_login_step(step: &LoginStep) -> Result<(), FrameError> {
    match step {
        LoginStep::DisplayQr { data, expires_at } => {
            text(data, 1, 4096)?;
            text(expires_at, 1, 64)
        }
        LoginStep::DisplayCode { code, expires_at } => {
            text(code, 1, 32)?;
            optional_text(expires_at.as_deref(), 1, 64)
        }
        LoginStep::UserInput {
            fields,
            submit_label,
        } => {
            if fields.is_empty() || fields.len() > LOGIN_FIELDS_MAX {
                return Err(FrameError::Invalid("login fields"));
            }
            for field in fields {
                snake_id(&field.id, 32)?;
                text(&field.label, 1, 64)?;
                optional_text(field.placeholder.as_deref(), 1, 64)?;
                if field.max_length == 0
                    || usize::from(field.max_length) > LOGIN_FIELD_VALUE_MAX_CHARS
                {
                    return Err(FrameError::Invalid("field max length"));
                }
            }
            text(submit_label, 1, 32)
        }
        LoginStep::Wait { message } => optional_text(message.as_deref(), 1, 256),
        LoginStep::Complete {
            account_id,
            display_name,
        } => {
            text(account_id, 1, 128)?;
            text(display_name, 1, 128)
        }
        LoginStep::Failed { code, message } => {
            snake_id(code, 64)?;
            optional_text(message.as_deref(), 1, 512)
        }
        LoginStep::Cancelled {} => Ok(()),
    }
}

fn validate_network_list(networks: &[String]) -> Result<(), FrameError> {
    if networks.len() > NETWORKS_MAX {
        return Err(FrameError::Invalid("networks"));
    }
    networks
        .iter()
        .try_for_each(|network| validate_network_id(network))
}

fn validate_network_id(value: &str) -> Result<(), FrameError> {
    let valid = (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if valid {
        Ok(())
    } else {
        Err(FrameError::Invalid("network id"))
    }
}

/// `[a-z0-9_]` identifiers, 1 to `max` bytes.
fn snake_id(value: &str, max: usize) -> Result<(), FrameError> {
    let valid = (1..=max).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if valid {
        Ok(())
    } else {
        Err(FrameError::Invalid("identifier"))
    }
}

/// Non-NUL text whose length in characters lies in `min..=max`.
fn text(value: &str, min: usize, max: usize) -> Result<(), FrameError> {
    let chars = value.chars().count();
    if (min..=max).contains(&chars) && !value.contains('\0') {
        Ok(())
    } else {
        Err(FrameError::Invalid("text bounds"))
    }
}

fn optional_text(value: Option<&str>, min: usize, max: usize) -> Result<(), FrameError> {
    value.map_or(Ok(()), |value| text(value, min, max))
}

/// Base64 (standard alphabet, padded) that decodes to exactly `bytes` bytes.
fn exact_base64(value: &str, bytes: usize) -> Result<(), FrameError> {
    if value.len() != bytes.div_ceil(3) * 4 {
        return Err(FrameError::Invalid("base64 length"));
    }
    let decoded = STANDARD
        .decode(value)
        .map_err(|_| FrameError::Invalid("base64"))?;
    if decoded.len() == bytes {
        Ok(())
    } else {
        Err(FrameError::Invalid("base64 length"))
    }
}

/// Accepts only the lowercase hyphenated form, the same form the Go peer emits.
fn canonical_uuid(value: &str) -> Option<Uuid> {
    let parsed = Uuid::parse_str(value).ok()?;
    (parsed.hyphenated().to_string() == value).then_some(parsed)
}

/// Parses a canonical decimal u64: digits only, no sign, no leading zero except `0`.
fn parse_decimal_u64(value: &str) -> Result<u64, &'static str> {
    let valid = !value.is_empty()
        && value.len() <= 20
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && (value == "0" || !value.starts_with('0'));
    if !valid {
        return Err("decimal sequence");
    }
    value.parse::<u64>().map_err(|_| "decimal sequence")
}

mod wire_uuid {
    use super::*;

    pub fn serialize<S: Serializer>(value: &Uuid, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.hyphenated().to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
        let value = String::deserialize(deserializer)?;
        canonical_uuid(&value).ok_or_else(|| de::Error::custom("non-canonical uuid"))
    }
}

mod wire_u64 {
    use super::*;

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let value = String::deserialize(deserializer)?;
        parse_decimal_u64(&value).map_err(de::Error::custom)
    }
}

mod wire_opt_u64 {
    use super::*;

    pub fn serialize<S: Serializer>(value: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_str(&value.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|value| parse_decimal_u64(&value).map_err(de::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    const FIXTURES: &str =
        include_str!("../../../packages/contracts/fixtures/connector-frames.json");

    #[derive(Deserialize)]
    struct Fixtures {
        valid: Vec<ValidCase>,
        invalid: Vec<InvalidCase>,
        generated: Vec<GeneratedCase>,
    }

    /// Compact descriptor: `template` holds exactly one `FILL` token, replaced by `unit` repeated
    /// `count` times. The Go test expands descriptors the same way.
    #[derive(Deserialize)]
    struct GeneratedCase {
        name: String,
        template: String,
        fill: Fill,
        expect: String,
    }

    #[derive(Deserialize)]
    struct Fill {
        unit: String,
        count: usize,
    }

    const FILL_TOKEN: &str = "FILL";

    fn expand(case: &GeneratedCase) -> String {
        assert_eq!(
            case.template.matches(FILL_TOKEN).count(),
            1,
            "{} needs exactly one FILL",
            case.name
        );
        case.template
            .replace(FILL_TOKEN, &case.fill.unit.repeat(case.fill.count))
    }

    /// Explicit and generated cases with the given expectation, as (name, frame text).
    fn cases(expect: &str) -> Vec<(String, String)> {
        let fixtures = fixtures();
        let explicit: Vec<(String, String)> = if expect == "valid" {
            fixtures
                .valid
                .into_iter()
                .map(|c| (c.name, c.json))
                .collect()
        } else {
            fixtures
                .invalid
                .into_iter()
                .map(|c| (c.name, c.json))
                .collect()
        };
        let generated = fixtures
            .generated
            .iter()
            .filter(|case| case.expect == expect)
            .map(|case| (case.name.clone(), expand(case)));
        explicit.into_iter().chain(generated).collect()
    }

    #[derive(Deserialize)]
    struct ValidCase {
        name: String,
        json: String,
    }

    #[derive(Deserialize)]
    struct InvalidCase {
        name: String,
        json: String,
        #[allow(dead_code)]
        reason: String,
    }

    fn fixtures() -> Fixtures {
        serde_json::from_str(FIXTURES).expect("shared connector frame fixtures parse")
    }

    fn sample_uuid() -> Uuid {
        Uuid::parse_str("0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f").unwrap()
    }

    fn sample_frame(body: Body) -> Frame {
        Frame {
            id: sample_uuid(),
            reply_to: None,
            body,
        }
    }

    #[test]
    fn every_valid_shared_fixture_decodes_and_round_trips() {
        let cases = cases("valid");
        assert!(cases.len() >= 20);
        for (name, json) in cases {
            let frame = decode(json.as_bytes())
                .unwrap_or_else(|error| panic!("{name} should decode: {error}"));
            let encoded =
                encode(&frame).unwrap_or_else(|error| panic!("{name} should encode: {error}"));
            let again = decode(&encoded[4..])
                .unwrap_or_else(|error| panic!("{name} should round trip: {error}"));
            assert_eq!(again, frame, "{name} round trip");
        }
    }

    #[test]
    fn every_invalid_shared_fixture_is_refused() {
        let cases = cases("invalid");
        assert!(cases.len() >= 20);
        for (name, json) in cases {
            assert!(decode(json.as_bytes()).is_err(), "{name} must be refused");
        }
    }

    #[test]
    fn generated_limit_cases_sit_exactly_on_both_sides_of_the_payload_bound() {
        let valid = cases("valid");
        let invalid = cases("invalid");
        assert!(
            valid
                .iter()
                .any(|(name, _)| name == "event_payload_at_512kib_as_written")
        );
        assert!(
            invalid
                .iter()
                .any(|(name, _)| name == "event_payload_512kib_plus_one_as_written")
        );
    }

    #[test]
    fn length_prefix_refuses_zero_and_oversize_before_allocation() {
        assert!(matches!(
            frame_body_len(0_u32.to_be_bytes()),
            Err(FrameError::BadLength(0))
        ));
        let too_big = u32::try_from(MAX_FRAME_BYTES + 1).unwrap();
        assert!(matches!(
            frame_body_len(too_big.to_be_bytes()),
            Err(FrameError::BadLength(_))
        ));
        let max = u32::try_from(MAX_FRAME_BYTES).unwrap();
        assert_eq!(frame_body_len(max.to_be_bytes()).unwrap(), MAX_FRAME_BYTES);
    }

    #[test]
    fn read_frame_refuses_oversize_header_without_body() {
        let header = u32::try_from(MAX_FRAME_BYTES + 1).unwrap().to_be_bytes();
        let mut reader = std::io::Cursor::new(header.to_vec());
        assert!(matches!(
            read_frame(&mut reader),
            Err(FrameError::BadLength(_))
        ));
    }

    #[test]
    fn write_then_read_round_trips_through_the_prefix() {
        let frame = sample_frame(Body::Ack(Ack { seq: 42 }));
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &frame).unwrap();
        let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(length, bytes.len() - 4);
        assert_eq!(read_frame(&mut bytes.as_slice()).unwrap(), frame);
    }

    #[test]
    fn duplicate_keys_are_refused_at_every_depth() {
        let envelope = r#"{"v":1,"v":1,"id":"0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f","type":"ack","body":{"seq":"1"}}"#;
        assert!(decode(envelope.as_bytes()).is_err());
        let nested = r#"{"v":1,"id":"0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f","type":"event","body":{"seq":"1","network":"fake","accountId":"a","kind":"message","payload":{"x":1,"x":2}}}"#;
        assert!(decode(nested.as_bytes()).is_err());
    }

    #[test]
    fn decimal_sequences_are_canonical() {
        assert_eq!(parse_decimal_u64("0"), Ok(0));
        assert_eq!(parse_decimal_u64("18446744073709551615"), Ok(u64::MAX));
        for bad in ["", "01", "+1", "-1", " 1", "18446744073709551616", "1.0"] {
            assert!(parse_decimal_u64(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn base64_tokens_must_decode_to_exactly_32_bytes() {
        let thirty_two = STANDARD.encode([7_u8; 32]);
        let thirty_one = STANDARD.encode([7_u8; 31]);
        assert!(exact_base64(&thirty_two, 32).is_ok());
        assert!(exact_base64(&thirty_one, 32).is_err());
    }

    #[test]
    fn media_chunk_bounds_follow_the_decoded_size() {
        let at_limit = STANDARD.encode(vec![0_u8; MEDIA_CHUNK_MAX_BYTES]);
        let over_limit = STANDARD.encode(vec![0_u8; MEDIA_CHUNK_MAX_BYTES + 1]);
        let chunk = |data: String| {
            Body::MediaChunk(MediaChunk {
                fetch_id: sample_uuid(),
                offset: 0,
                data_base64: data,
                last: true,
            })
        };
        assert!(chunk(at_limit).validate().is_ok());
        assert!(chunk(over_limit).validate().is_err());
    }

    #[test]
    fn media_chunk_decode_uses_zeroizing_storage_and_refuses_malformed_data() {
        let decoded: zeroize::Zeroizing<Vec<u8>> = decode_media_chunk("aGk=").unwrap();
        assert_eq!(&*decoded, b"hi");
        assert!(decode_media_chunk("aGk!").is_err());
    }

    #[test]
    fn uuids_must_be_lowercase_hyphenated() {
        let upper = json!({"v": 1, "id": "0F8D3C2E-5B7A-4C1D-9E2F-3A4B5C6D7E8F", "type": "pause", "body": {}});
        assert!(decode(upper.to_string().as_bytes()).is_err());
        let simple =
            json!({"v": 1, "id": "0f8d3c2e5b7a4c1d9e2f3a4b5c6d7e8f", "type": "pause", "body": {}});
        assert!(decode(simple.to_string().as_bytes()).is_err());
    }

    #[test]
    fn event_payload_is_measured_as_written_not_reserialized() {
        // Each `\u00e9` is six bytes on the wire and two once reserialized, so the escaped form
        // is the one that reaches the 512 KiB limit.
        let escaped = "\\u00e9".repeat(87_380);
        let at_limit = format!(
            r#"{{"v":1,"id":"{}","type":"event","body":{{"seq":"1","network":"fake-net","accountId":"a","kind":"message","payload":{{"x":"{escaped}"}}}}}}"#,
            sample_uuid()
        );
        assert_eq!(
            event_payload_wire_len(&at_limit).unwrap(),
            EVENT_PAYLOAD_MAX_BYTES
        );
        assert!(decode(at_limit.as_bytes()).is_ok());
        let over = at_limit.replace(r#"{"x":"#, r#"{"x":"a"#);
        assert!(decode(over.as_bytes()).is_err());
    }

    #[test]
    fn non_object_body_with_unknown_type_is_malformed_not_unsupported() {
        let frame = json!({"v": 1, "id": "0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f", "type": "bogus", "body": []});
        assert!(matches!(
            decode(frame.to_string().as_bytes()),
            Err(FrameError::Envelope(_))
        ));
    }

    #[test]
    fn positional_arrays_are_refused_at_envelope_body_and_nested_levels() {
        let id = "0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f";
        let positional_envelope = format!(r#"[1,"{id}",null,"pause",{{}}]"#);
        let positional_body = format!(r#"{{"v":1,"id":"{id}","type":"ack","body":["1"]}}"#);
        let positional_nested = format!(
            r#"{{"v":1,"id":"{id}","type":"hello_ok","body":{{"bridgeVersion":"0.1.0","networks":[["fake-net","Fake",[]]]}}}}"#
        );
        for case in [positional_envelope, positional_body, positional_nested] {
            assert!(decode(case.as_bytes()).is_err(), "{case} must be refused");
        }
    }

    #[test]
    fn account_state_accepts_a_reply_to_the_logout_that_caused_it() {
        let text = r#"{"v":1,"id":"0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f","replyTo":"1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d","type":"account_state","body":{"network":"whatsapp","accountId":"acct1","state":"logged_out"}}"#;
        let frame = decode(text.as_bytes()).unwrap();
        assert_eq!(
            frame.reply_to,
            Some(Uuid::parse_str("1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d").unwrap())
        );
        assert!(matches!(
            frame.body,
            Body::AccountState(ref state) if state.state == ConnectorAccountState::LoggedOut
        ));
        let encoded = encode(&frame).unwrap();
        assert_eq!(decode(&encoded[4..]).unwrap(), frame);
    }

    #[test]
    fn encode_writes_empty_lists_as_arrays_and_rechecks_outbound_bytes() {
        let frame = sample_frame(Body::HelloOk(HelloOk {
            bridge_version: "0.1.0".into(),
            networks: vec![],
        }));
        let bytes = encode(&frame).unwrap();
        assert!(String::from_utf8_lossy(&bytes[4..]).contains(r#""networks":[]"#));
        let oversize = sample_frame(Body::Event(Event {
            seq: 1,
            network: "fake-net".into(),
            account_id: "a".into(),
            kind: EventKind::Message,
            payload: json!({"x": "a".repeat(EVENT_PAYLOAD_MAX_BYTES)}),
        }));
        assert!(encode(&oversize).is_err());
    }

    #[test]
    fn media_chunk_must_fit_the_remaining_object_size() {
        let chunk = |offset: u64, bytes: usize| {
            Body::MediaChunk(MediaChunk {
                fetch_id: sample_uuid(),
                offset,
                data_base64: STANDARD.encode(vec![0_u8; bytes]),
                last: true,
            })
        };
        let last_fit = MEDIA_MAX_BYTES - MEDIA_CHUNK_MAX_BYTES as u64;
        assert!(chunk(last_fit, MEDIA_CHUNK_MAX_BYTES).validate().is_ok());
        assert!(chunk(MEDIA_MAX_BYTES - 4, 5).validate().is_err());
        assert!(chunk(MEDIA_MAX_BYTES, 1).validate().is_err());
        assert!(chunk(MEDIA_MAX_BYTES, 0).validate().is_ok());
    }

    #[test]
    fn unknown_type_reports_the_frame_id_for_an_error_reply() {
        let frame = json!({"v": 1, "id": "0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f", "type": "bogus", "body": {}});
        assert!(matches!(
            decode(frame.to_string().as_bytes()),
            Err(FrameError::Unsupported { .. })
        ));
    }
}
