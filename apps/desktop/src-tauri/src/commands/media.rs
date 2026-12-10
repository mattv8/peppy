//! Attachment, pasted-media, media-viewer and media-protocol IPC commands.

use crate::*;
use tauri::State;

#[cfg(test)]
mod media_viewer_label_tests {
    use super::media_viewer_conversation;

    #[test]
    fn accepts_only_the_final_numeric_media_suffix() {
        let conversation = "00000000-0000-0000-0000-000000000001";
        assert!(media_viewer_conversation(&format!("media-{conversation}-42")).is_some());
        for label in [
            format!("media-{conversation}"),
            format!("media-{conversation}-"),
            format!("media-{conversation}-not-a-number"),
            format!("media-{conversation}-4x"),
            format!("media-{conversation}-4-extra"),
            "media-not-a-uuid-1".into(),
            format!("composer-{conversation}"),
        ] {
            assert!(media_viewer_conversation(&label).is_none(), "{label}");
        }
    }
}

#[tauri::command]
pub(crate) async fn pick_attachments(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<Vec<dto::AttachmentView>> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    attachment_retention::ensure_negotiated(&session)?;
    let paths = dialogs::pick_files(&app, "Attach files (encrypted before upload)").await?;
    if paths.len() > 10 {
        return Err(BridgeError::new(
            "invalid-attachment",
            "Select at most 10 files.",
        ));
    }
    blocking(move || {
        paths
            .iter()
            .map(|path| session.prepare_attachment(path))
            .collect()
    })
    .await
}

pub(crate) const MAX_PASTED_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;

pub(crate) fn pasted_attachment_name(header: Option<&tauri::http::HeaderValue>) -> String {
    header
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .ok()
        })
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(255).collect())
        .unwrap_or_else(|| "pasted-image".into())
}

pub(crate) fn pasted_attachment_type(
    header: Option<&tauri::http::HeaderValue>,
) -> BridgeResult<&str> {
    match header.and_then(|value| value.to_str().ok()) {
        Some(media_type @ ("image/png" | "image/jpeg" | "image/gif" | "image/webp")) => {
            Ok(media_type)
        }
        _ => Err(BridgeError::new(
            "invalid-attachment",
            "Pasted attachments must be PNG, JPEG, GIF, or WebP images.",
        )),
    }
}

pub(crate) fn validate_pasted_attachment_size(bytes: usize) -> BridgeResult<()> {
    if bytes == 0 {
        return Err(BridgeError::new(
            "invalid-attachment",
            "The pasted image is empty.",
        ));
    }
    if bytes > MAX_PASTED_ATTACHMENT_BYTES {
        return Err(BridgeError::new(
            "invalid-attachment",
            "Pasted images must be 32 MiB or smaller.",
        ));
    }
    Ok(())
}

pub(crate) fn pasted_attachment_bytes(body: &tauri::ipc::InvokeBody) -> BridgeResult<&[u8]> {
    match body {
        tauri::ipc::InvokeBody::Raw(bytes) => Ok(bytes),
        _ => Err(BridgeError::new(
            "invalid-attachment",
            "Pasted image data must be sent as raw bytes.",
        )),
    }
}

pub(crate) fn validate_pasted_attachment_media_type(
    bytes: &[u8],
    declared_type: &str,
) -> BridgeResult<()> {
    let sniffed_type = media::sniff_media_type(&bytes[..bytes.len().min(32)]);
    if sniffed_type == declared_type
        && matches!(
            sniffed_type,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        )
    {
        Ok(())
    } else {
        Err(BridgeError::new(
            "invalid-attachment",
            "The pasted data is not a supported image.",
        ))
    }
}

#[cfg(test)]
mod pasted_attachment_tests {
    use super::*;

    #[test]
    fn pasted_attachment_name_decodes_percent_encoded_utf8_and_falls_back() {
        let name = tauri::http::HeaderValue::from_static("Pasted%20image%20%F0%9F%96%BC.png");
        assert_eq!(pasted_attachment_name(Some(&name)), "Pasted image 🖼.png");
        assert_eq!(pasted_attachment_name(None), "pasted-image");
        let invalid = tauri::http::HeaderValue::from_static("%FF");
        assert_eq!(pasted_attachment_name(Some(&invalid)), "pasted-image");
    }

    #[test]
    fn pasted_attachment_rejects_disallowed_types() {
        let type_header = tauri::http::HeaderValue::from_static("image/svg+xml");
        assert_eq!(
            pasted_attachment_type(Some(&type_header)).unwrap_err().code,
            "invalid-attachment"
        );
    }

    #[test]
    fn pasted_attachment_requires_a_raw_body_and_type_header() {
        assert_eq!(
            pasted_attachment_bytes(&tauri::ipc::InvokeBody::Json(serde_json::Value::Null))
                .unwrap_err()
                .code,
            "invalid-attachment"
        );
        assert_eq!(
            pasted_attachment_type(None).unwrap_err().code,
            "invalid-attachment"
        );
    }

    #[test]
    fn pasted_attachment_raw_bytes_are_only_admitted_after_type_validation() {
        let png = crate::media::tests::sample_png(1, 1);
        let raw = tauri::ipc::InvokeBody::Raw(png.clone());
        let media_type = tauri::http::HeaderValue::from_static("image/png");

        let bytes = pasted_attachment_bytes(&raw).unwrap();
        pasted_attachment_type(Some(&media_type)).unwrap();
        validate_pasted_attachment_size(bytes.len()).unwrap();
        validate_pasted_attachment_media_type(bytes, "image/png").unwrap();

        assert_eq!(bytes, png);
    }

    #[test]
    fn pasted_attachment_rejects_declared_and_sniffed_type_mismatches() {
        let png = crate::media::tests::sample_png(1, 1);
        assert_eq!(
            validate_pasted_attachment_media_type(&png, "image/jpeg")
                .unwrap_err()
                .code,
            "invalid-attachment"
        );
        assert_eq!(
            validate_pasted_attachment_media_type(b"not an image", "image/png")
                .unwrap_err()
                .code,
            "invalid-attachment"
        );
    }

    #[test]
    fn pasted_attachment_rejects_empty_and_oversized_bodies() {
        assert_eq!(
            validate_pasted_attachment_size(0).unwrap_err().code,
            "invalid-attachment"
        );
        assert_eq!(
            validate_pasted_attachment_size(MAX_PASTED_ATTACHMENT_BYTES + 1)
                .unwrap_err()
                .code,
            "invalid-attachment"
        );
    }
}

#[tauri::command]
pub(crate) async fn prepare_pasted_attachment(
    state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> BridgeResult<dto::AttachmentView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    attachment_retention::ensure_negotiated(&session)?;
    let media_type = pasted_attachment_type(request.headers().get("peppy-attachment-type"))?;
    let name = pasted_attachment_name(request.headers().get("peppy-attachment-name"));
    let bytes = pasted_attachment_bytes(request.body())?;
    validate_pasted_attachment_size(bytes.len())?;
    validate_pasted_attachment_media_type(bytes, media_type)?;
    // Tauri's Request borrows its InvokeBody; blocking work needs owned bytes past this invoke.
    let bytes = bytes.to_vec();
    let media_type = media_type.to_owned();
    blocking(move || session.prepare_attachment_bytes(&bytes, &media_type, &name)).await
}

pub(crate) fn safe_suggested_filename(name: &str, media_type: &str) -> String {
    let value: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '/' | '\\' | ':')
                && !matches!(*c as u32, 0x200e..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
        })
        .take(128)
        .collect();
    let stem = value
        .trim()
        .trim_matches('.')
        .split('.')
        .next()
        .unwrap_or("attachment");
    let extension = match media_type {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "video/3gpp" => "3gp",
        "video/mp4" => "mp4",
        "audio/amr" => "amr",
        "audio/mpeg" => "mp3",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/aac" => "aac",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/wav" => "wav",
        "text/x-vcard" | "text/vcard" => "vcf",
        "application/smil" => "smil",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => "bin",
    };
    format!(
        "{}.{}",
        if stem.is_empty() { "attachment" } else { stem },
        extension
    )
}

#[cfg(test)]
mod mms_filename_tests {
    use super::safe_suggested_filename;
    #[test]
    fn suggested_filename_removes_spoofing_and_uses_verified_extension() {
        assert_eq!(
            safe_suggested_filename("../invoice\u{202e}fdp.exe", "application/pdf"),
            "invoicefdp.pdf"
        );
        assert_eq!(
            safe_suggested_filename("\0...", "unknown/type"),
            "attachment.bin"
        );
        for (media_type, extension) in [
            ("image/heic", "heic"),
            ("video/3gpp", "3gp"),
            ("video/mp4", "mp4"),
            ("audio/amr", "amr"),
            ("audio/mpeg", "mp3"),
            ("audio/ogg", "ogg"),
            ("audio/opus", "ogg"),
            ("audio/aac", "aac"),
            ("audio/mp4", "m4a"),
            ("audio/x-m4a", "m4a"),
            ("audio/wav", "wav"),
            ("text/x-vcard", "vcf"),
            ("text/vcard", "vcf"),
            ("application/smil", "smil"),
        ] {
            assert_eq!(
                safe_suggested_filename("media.original", media_type),
                format!("media.{extension}")
            );
        }
    }
}

pub(crate) async fn check_attachment_window_scope(
    state: &AppState,
    session: &Arc<Session>,
    window: &tauri::WebviewWindow,
    id: &str,
) -> BridgeResult<()> {
    if !session.networks_shown() {
        let id = AttachmentId::from_str(id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        let session = session.clone();
        blocking(move || session.check_attachment_distribution(id)).await?;
    }
    if window.label() == tray::MAIN {
        return Ok(());
    }
    let conversation = scoped_window_conversation(state, window.label(), session)?;
    window_conversation_scope(state, window.label(), session, conversation)?;
    let (session, id) = (session.clone(), id.to_owned());
    let belongs = blocking(move || session.attachment_in_conversation(&id, conversation)).await?;
    belongs.then_some(()).ok_or_else(window_error)
}

pub(crate) async fn check_media_preview_window_scope(
    state: &AppState,
    session: &Arc<Session>,
    window: &tauri::WebviewWindow,
    message_id: &str,
) -> BridgeResult<()> {
    if !session.networks_shown() {
        let session = session.clone();
        let message_id = message_id.to_owned();
        blocking(move || session.check_message_distribution(&message_id)).await?;
    }
    if window.label() == tray::MAIN {
        return Ok(());
    }
    let conversation = scoped_window_conversation(state, window.label(), session)?;
    window_conversation_scope(state, window.label(), session, conversation)?;
    let (session, message_id) = (session.clone(), message_id.to_owned());
    let message_conversation =
        blocking(move || session.media_preview_message_conversation(&message_id)).await?;
    (message_conversation == conversation.to_string())
        .then_some(())
        .ok_or_else(window_error)
}

pub(crate) async fn demand_attachment_if_needed(
    session: &Arc<Session>,
    attachment: AttachmentId,
) -> BridgeResult<bool> {
    let client = session.client.clone();
    let demanded = blocking(move || {
        if client
            .attachment_download_requested(attachment)
            .map_err(core_error)?
        {
            return Ok(false);
        }
        client
            .request_attachment_download(attachment)
            .map_err(core_error)?;
        Ok(true)
    })
    .await?;
    if demanded {
        session.request_work();
        session.notify();
    }
    Ok(demanded)
}

pub(crate) struct NativeImageClipboard;

impl clipboard_image::ClipboardImageWriter for NativeImageClipboard {
    type Error = ();

    fn write_rgba(
        &mut self,
        image: clipboard_image::ClipboardRgbaImage,
    ) -> Result<(), Self::Error> {
        let image = arboard::ImageData {
            width: usize::try_from(image.width).map_err(|_| ())?,
            height: usize::try_from(image.height).map_err(|_| ())?,
            bytes: image.bytes.into(),
        };
        set_native_clipboard_image(image)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn set_native_clipboard_image(image: arboard::ImageData<'static>) -> Result<(), ()> {
    let mut owner = IMAGE_CLIPBOARD
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| ())?;
    if owner.is_none() {
        *owner = Some(arboard::Clipboard::new().map_err(|_| ())?);
    }
    owner.as_mut().ok_or(())?.set_image(image).map_err(|_| ())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn set_native_clipboard_image(image: arboard::ImageData<'static>) -> Result<(), ()> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_image(image))
        .map_err(|_| ())
}

pub(crate) fn clipboard_image_error(error: clipboard_image::ClipboardImageError) -> BridgeError {
    match error {
        clipboard_image::ClipboardImageError::Unsupported => BridgeError::new(
            "unsupported",
            "Only PNG, JPEG, WebP, and GIF images can be copied.",
        ),
        clipboard_image::ClipboardImageError::SourceTooLarge
        | clipboard_image::ClipboardImageError::DecodedTooLarge => {
            BridgeError::new("media-too-large", "This image is too large to copy safely.")
        }
        clipboard_image::ClipboardImageError::Invalid => BridgeError::new(
            "attachment-invalid",
            "The image could not be decoded for copying.",
        ),
        clipboard_image::ClipboardImageError::ClipboardUnavailable => BridgeError::new(
            "clipboard-unavailable",
            "The system clipboard is unavailable. Try again.",
        ),
    }
}

pub(crate) struct PreparedClipboardImage {
    _lease: RetainedAttachment,
    plaintext: NativePlaintextFile,
    image: clipboard_image::ClipboardRgbaImage,
}

pub(crate) struct RetainedAttachment {
    session: Arc<Session>,
    attachment: AttachmentId,
}

impl Drop for RetainedAttachment {
    fn drop(&mut self) {
        let _ = self
            .session
            .client
            .release_attachment_ciphertext(self.attachment);
    }
}

#[tauri::command]
pub(crate) async fn retry_attachment(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &id).await?;
    let s = session.clone();
    blocking(move || s.retry_attachment(&id)).await?;
    session.notify();
    Ok(())
}

#[tauri::command]
pub(crate) async fn retry_rcs_media_download(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    message_id: String,
    attachment_index: u32,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let message_id = MessageId::from_str(&message_id)
        .map_err(|_| BridgeError::new("invalid-request", "The message ID is invalid."))?;
    check_media_preview_window_scope(&state, &session, &window, &message_id.to_string()).await?;
    let client = session.client.clone();
    blocking(move || {
        client
            .demand_rcs_media_retry_for_attachment(message_id, attachment_index)
            .map_err(core_error)
    })
    .await?;
    session.notify();
    Ok(())
}

#[tauri::command]
pub(crate) async fn save_attachment(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<bool> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &id).await?;
    let attachment = AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let s = session.clone();
    let info = blocking(move || s.client.attachment_info(attachment).map_err(core_error)).await?;
    if !info.state.is_local() {
        demand_attachment_if_needed(&session, attachment).await?;
        return Err(BridgeError::new(
            "media-pending",
            "The attachment is downloading. Try Save again when it is ready.",
        ));
    }
    let Some(destination) = dialogs::save_file(
        &app,
        "Save attachment",
        &safe_suggested_filename(&info.display_name, &info.media_type),
    )
    .await?
    else {
        return Ok(false);
    };
    blocking(move || session.save_attachment(&id, &destination)).await?;
    Ok(true)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenMediaView {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    byte_size: Option<u64>,
}

#[cfg(target_os = "windows")]
pub(crate) fn media_capability_url(token: &str) -> String {
    format!("http://peppy-media.localhost/{token}")
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn media_capability_url(token: &str) -> String {
    format!("peppy-media://localhost/{token}")
}

pub(crate) fn media_capability_token(url: &str) -> Option<&str> {
    let prefix = if cfg!(target_os = "windows") {
        "http://peppy-media.localhost/"
    } else {
        "peppy-media://localhost/"
    };
    let token = url.strip_prefix(prefix)?;
    (!token.is_empty() && !token.contains('/')).then_some(token)
}

pub(crate) fn inline_media_type(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/jpeg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        #[cfg(target_os = "macos")]
        "image/heic" => Some("image/heic"),
        #[cfg(target_os = "macos")]
        "image/heif" => Some("image/heif"),
        "video/mp4" => Some("video/mp4"),
        "video/3gpp" => Some("video/3gpp"),
        "audio/mpeg" => Some("audio/mpeg"),
        "audio/amr" => Some("audio/amr"),
        "audio/ogg" => Some("audio/ogg"),
        "audio/opus" => Some("audio/opus"),
        "audio/aac" => Some("audio/aac"),
        "audio/mp4" => Some("audio/mp4"),
        "audio/x-m4a" => Some("audio/x-m4a"),
        "audio/wav" => Some("audio/wav"),
        _ => None,
    }
}

pub(crate) fn store_media_capability(
    state: &AppState,
    session: Arc<Session>,
    window_label: &str,
    info: AttachmentInfo,
    plaintext: NativePlaintextFile,
) -> BridgeResult<StoredMediaCapability> {
    let media_type = inline_media_type(&info.media_type).ok_or_else(|| {
        BridgeError::new(
            "unsupported",
            "Save this media to open it in another application.",
        )
    })?;
    if info.plaintext_bytes > MAX_INLINE_MEDIA_BYTES {
        return Err(BridgeError::new(
            "media-too-large",
            "This media item is too large to open safely.",
        ));
    }
    let mut capabilities = state
        .media_capabilities
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    let mut released = Vec::new();
    while capabilities.len() >= MAX_OPEN_MEDIA_CAPABILITIES
        || capabilities
            .values()
            .map(|capability| capability.plaintext_bytes)
            .sum::<u64>()
            + info.plaintext_bytes
            > MAX_OPEN_MEDIA_BYTES
    {
        let Some(token) = capabilities
            .iter()
            .min_by_key(|(_, capability)| capability.opened_at)
            .map(|(token, _)| token.clone())
        else {
            break;
        };
        if let Some(capability) = capabilities.remove(&token) {
            released.push((capability.session, capability.attachment_id));
        }
    }
    let token = uuid::Uuid::new_v4().to_string();
    capabilities.insert(
        token.clone(),
        MediaCapability {
            session,
            attachment_id: info.attachment_id,
            window_label: window_label.to_owned(),
            media_type: media_type.to_owned(),
            plaintext_bytes: info.plaintext_bytes,
            plaintext,
            opened_at: Instant::now(),
        },
    );
    Ok((
        OpenMediaView {
            state: "ready",
            url: Some(media_capability_url(&token)),
            media_type: Some(media_type.to_owned()),
            byte_size: Some(info.plaintext_bytes),
        },
        released,
    ))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaCursorInput {
    sort_at_ms: String,
    local_order: String,
    message_id: String,
    attachment_position: u32,
}

impl TryFrom<MediaCursorInput> for peppy_client_core::MediaCursor {
    type Error = BridgeError;

    fn try_from(value: MediaCursorInput) -> Result<Self, Self::Error> {
        Ok(Self {
            sort_at_ms: value
                .sort_at_ms
                .parse()
                .map_err(|_| BridgeError::new("invalid-request", "The media cursor is invalid."))?,
            local_order: value
                .local_order
                .parse()
                .map_err(|_| BridgeError::new("invalid-request", "The media cursor is invalid."))?,
            message_id: value
                .message_id
                .parse()
                .map_err(|_| BridgeError::new("invalid-request", "The media cursor is invalid."))?,
            attachment_position: value.attachment_position,
        })
    }
}

#[tauri::command]
pub(crate) async fn request_attachment_download(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &id).await?;
    let attachment = AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    demand_attachment_if_needed(&session, attachment).await?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn hydrate_media_preview(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    message_id: String,
    id: String,
) -> BridgeResult<dto::AttachmentView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let _media_read = state
        .media_read_budget
        .try_acquire()
        .ok_or_else(|| BridgeError::new("media-busy", "Media is busy. Try again shortly."))?;
    check_media_preview_window_scope(&state, &session, &window, &message_id).await?;
    AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let requested_message_id = message_id;
    let requested_id = id;
    let preview_session = session.clone();
    let preview = blocking(move || {
        preview_session.hydrate_media_preview(&requested_message_id, &requested_id)
    })
    .await?;
    if state.app_locked.load(Ordering::Acquire) || !session_is_current(&state, &session).await {
        return Err(BridgeError::new("locked", "Peppy is locked."));
    }
    Ok(preview)
}

#[tauri::command]
pub(crate) async fn copy_attachment_image(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &id).await?;
    let attachment = AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let _media_read = state
        .media_read_budget
        .try_acquire()
        .ok_or_else(|| BridgeError::new("media-busy", "Media is busy. Try Copy again shortly."))?;
    let info_session = session.clone();
    let info = blocking(move || {
        let info = info_session
            .client
            .attachment_info(attachment)
            .map_err(core_error)?;
        if !clipboard_image::is_supported_media_type(&info.media_type) {
            return Err(clipboard_image_error(
                clipboard_image::ClipboardImageError::Unsupported,
            ));
        }
        if info.plaintext_bytes > media::MAX_IMAGE_SOURCE_BYTES {
            return Err(clipboard_image_error(
                clipboard_image::ClipboardImageError::SourceTooLarge,
            ));
        }
        Ok(info)
    })
    .await?;
    if !info.state.is_local() {
        demand_attachment_if_needed(&session, attachment).await?;
        return Err(BridgeError::new(
            "media-pending",
            "The attachment is downloading. Try Copy again when it is ready.",
        ));
    }
    let prepared_session = session.clone();
    let prepared = blocking(move || {
        prepared_session
            .client
            .retain_attachment_ciphertext(attachment)
            .map_err(core_error)?;
        let lease = RetainedAttachment {
            session: prepared_session.clone(),
            attachment,
        };
        let plaintext = prepared_session
            .client
            .open_native_plaintext(attachment)
            .map_err(core_error)?;
        let image =
            clipboard_image::decode_authorized_image_file(plaintext.path(), &info.media_type)
                .map_err(clipboard_image_error)?;
        Ok(PreparedClipboardImage {
            _lease: lease,
            plaintext,
            image,
        })
    })
    .await?;
    let active = state.session.lock().await;
    if state.app_locked.load(Ordering::Acquire)
        || !active
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &session))
    {
        drop(active);
        drop(prepared);
        return Err(BridgeError::new("locked", "Peppy is locked."));
    }
    let PreparedClipboardImage {
        _lease,
        plaintext,
        image,
    } = prepared;
    let result = blocking(move || {
        let _lease = _lease;
        let _plaintext = plaintext;
        clipboard_image::write_rgba(&mut NativeImageClipboard, image).map_err(clipboard_image_error)
    })
    .await;
    drop(active);
    result
}

#[tauri::command]
pub(crate) async fn media_sync_request(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    attachment_ids: Vec<String>,
) -> BridgeResult<()> {
    if !(1..=MAX_MEDIA_SYNC_ATTACHMENTS).contains(&attachment_ids.len()) {
        return Err(BridgeError::new(
            "invalid-request",
            "Choose between one and 32 attachments to sync.",
        ));
    }
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    for id in &attachment_ids {
        check_attachment_window_scope(&state, &session, &window, id).await?;
    }
    let attachments = attachment_ids
        .iter()
        .map(|id| {
            AttachmentId::from_str(id).map_err(|_| {
                BridgeError::new("invalid-attachment", "The attachment ID is invalid.")
            })
        })
        .collect::<BridgeResult<Vec<_>>>()?;
    let client = session.client.clone();
    let report = blocking(move || {
        client
            .request_mms_media_sync(&attachments)
            .map_err(core_error)
    })
    .await?;
    if !report.requested.is_empty() {
        session.request_work();
        session.notify();
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn media_page(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    cursor: Option<MediaCursorInput>,
    limit: Option<usize>,
) -> BridgeResult<peppy_desktop_api::MediaPageView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let conversation = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    if window.label() != tray::MAIN {
        window_conversation_scope(&state, window.label(), &session, conversation)?;
    }
    let cursor = cursor
        .map(peppy_client_core::MediaCursor::try_from)
        .transpose()?;
    blocking(move || session.media_page(conversation, cursor.as_ref(), limit.unwrap_or(50))).await
}

#[tauri::command]
pub(crate) async fn open_media_viewer(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    attachment_id: String,
    message_id: String,
) -> BridgeResult<()> {
    require_media_viewer_parent(window.label())?;
    let conversation = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    let attachment = AttachmentId::from_str(&attachment_id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let message = MessageId::from_str(&message_id)
        .map_err(|_| BridgeError::new("invalid-request", "The message ID is invalid."))?;
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    if effective_composer_conversation(&state, window.label(), &session, Some(&conversation_id))?
        != Some(conversation)
    {
        return Err(window_error());
    }
    check_attachment_window_scope(&state, &session, &window, &attachment_id).await?;
    check_media_preview_window_scope(&state, &session, &window, &message_id).await?;
    let _window_permit = lifecycle::permit_window_creation(&app)?;
    let counter = state.next_media_viewer.fetch_add(1, Ordering::Relaxed);
    let label = format!("media-{conversation}-{counter}");
    let cascade = state
        .media_viewers
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .values()
        .filter(|viewer| viewer.conversation == conversation)
        .count() as i32
        * 24;
    let url = format!(
        "index.html?window=media&conversationId={conversation}&attachmentId={attachment}&messageId={message}"
    );
    let placement = media_viewer_position(&window, cascade);
    state
        .media_viewers
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .insert(
            label.clone(),
            MediaViewer {
                window: None,
                parent_label: window.label().to_owned(),
                conversation,
                session: session.clone(),
            },
        );
    let floating = heads_runtime::is_panel(&app, window.label());
    let builder =
        tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::App(url.into()))
            .title("Peppy media")
            .inner_size(420.0, 600.0)
            .min_inner_size(280.0, 240.0)
            .decorations(false)
            .resizable(true)
            .visible(false)
            .focused(true)
            .always_on_top(floating && cfg!(not(target_os = "macos")));
    let viewer = match builder.build() {
        Ok(viewer) => viewer,
        Err(_) => {
            if let Ok(mut viewers) = state.media_viewers.lock() {
                viewers.remove(&label);
            }
            return Err(BridgeError::new(
                "window",
                "Could not open the media viewer.",
            ));
        }
    };
    let registered = state
        .media_viewers
        .lock()
        .map(|mut viewers| {
            if let Some(entry) = viewers.get_mut(&label) {
                entry.window = Some(viewer.clone());
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if !registered {
        let _ = viewer.destroy();
        return Err(window_error());
    }
    #[cfg(target_os = "macos")]
    let _ = window_level::set_floating(&viewer.as_ref().window(), floating);
    if let Some(placement) = placement {
        #[cfg(not(target_os = "windows"))]
        let position =
            LogicalPosition::new(f64::from(placement.bounds.x), f64::from(placement.bounds.y));
        #[cfg(target_os = "windows")]
        let position = PhysicalPosition::new(placement.bounds.x, placement.bounds.y);
        #[cfg(not(target_os = "windows"))]
        let size = tauri::LogicalSize::new(
            f64::from(placement.bounds.width),
            f64::from(placement.bounds.height),
        );
        #[cfg(target_os = "windows")]
        let size = tauri::PhysicalSize::new(placement.bounds.width, placement.bounds.height);
        #[cfg(not(target_os = "windows"))]
        let minimum = tauri::LogicalSize::new(size.width.min(280.0), size.height.min(240.0));
        #[cfg(target_os = "windows")]
        let minimum = tauri::PhysicalSize::new(
            size.width
                .min((280.0 * placement.scale_factor).round() as u32),
            size.height
                .min((240.0 * placement.scale_factor).round() as u32),
        );
        if viewer.set_min_size(Some(minimum)).is_err()
            || viewer.set_size(size).is_err()
            || viewer.set_position(position).is_err()
        {
            close_media_viewer(&app, &label);
            return Err(BridgeError::new(
                "window",
                "Could not position the media viewer.",
            ));
        }
    }
    let parent_visible = app
        .get_webview_window(window.label())
        .and_then(|parent| parent.is_visible().ok())
        .unwrap_or(false);
    if !parent_visible || !session_is_current(&state, &session).await {
        close_media_viewer(&app, &label);
        return Err(BridgeError::new(
            "window",
            "The media viewer parent is no longer available.",
        ));
    }
    window_chrome::sync_webview_window(&viewer, false);
    if window_chrome::show_when_ready(&viewer).is_err() {
        close_media_viewer(&app, &label);
        return Err(BridgeError::new(
            "window",
            "Could not show the media viewer.",
        ));
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn media_page_around(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    attachment_id: String,
    message_id: Option<String>,
    limit: Option<usize>,
) -> BridgeResult<peppy_desktop_api::MediaPageAroundView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let conversation = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    let attachment = AttachmentId::from_str(&attachment_id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let message = message_id
        .map(|id| {
            MessageId::from_str(&id)
                .map_err(|_| BridgeError::new("invalid-request", "The message ID is invalid."))
        })
        .transpose()?;
    if window.label() != tray::MAIN {
        window_conversation_scope(&state, window.label(), &session, conversation)?;
    }
    blocking(move || {
        session.media_page_around(conversation, attachment, message, limit.unwrap_or(50))
    })
    .await
}

#[tauri::command]
pub(crate) async fn media_page_newer(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    cursor: MediaCursorInput,
    limit: Option<usize>,
) -> BridgeResult<peppy_desktop_api::MediaPageView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let conversation = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    if window.label() != tray::MAIN {
        window_conversation_scope(&state, window.label(), &session, conversation)?;
    }
    let cursor = peppy_client_core::MediaCursor::try_from(cursor)?;
    blocking(move || session.media_page_newer(conversation, &cursor, limit.unwrap_or(50))).await
}

#[tauri::command]
pub(crate) async fn open_media(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<OpenMediaView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &id).await?;
    let attachment = AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let acquired_session = session.clone();
    let ready = blocking(move || {
        acquired_session.check_attachment_distribution(attachment)?;
        let info = acquired_session
            .client
            .attachment_info(attachment)
            .map_err(core_error)?;
        if !info.state.is_local() {
            return Ok(None);
        }
        acquired_session
            .client
            .retain_attachment_ciphertext(attachment)
            .map_err(core_error)?;
        match acquired_session.client.open_native_plaintext(attachment) {
            Ok(plaintext) => {
                if let Err(error) = acquired_session.check_attachment_distribution(attachment) {
                    let _ = acquired_session
                        .client
                        .release_attachment_ciphertext(attachment);
                    return Err(error);
                }
                if let Err(error) = acquired_session
                    .client
                    .touch_attachment_ciphertext(attachment)
                {
                    let _ = acquired_session
                        .client
                        .release_attachment_ciphertext(attachment);
                    return Err(core_error(error));
                }
                Ok(Some((info, plaintext)))
            }
            Err(error) => {
                let _ = acquired_session
                    .client
                    .release_attachment_ciphertext(attachment);
                Err(core_error(error))
            }
        }
    })
    .await?;
    match ready {
        Some((info, plaintext)) => {
            let active = state.session.lock().await;
            if state.app_locked.load(Ordering::Acquire)
                || !active.as_ref().is_some_and(|current| {
                    !current.cancel.is_cancelled()
                        && !session.cancel.is_cancelled()
                        && Arc::ptr_eq(current, &session)
                })
            {
                drop(active);
                let release = session.clone();
                let _ = blocking(move || {
                    release
                        .client
                        .release_attachment_ciphertext(attachment)
                        .map_err(core_error)
                })
                .await;
                return Err(BridgeError::new("locked", "Peppy is locked."));
            }
            match store_media_capability(&state, session.clone(), window.label(), info, plaintext) {
                Ok((view, evicted)) => {
                    drop(active);
                    release_media_capabilities(&state, evicted).await;
                    Ok(view)
                }
                Err(error) => {
                    drop(active);
                    let release = session.clone();
                    let _ = blocking(move || {
                        release
                            .client
                            .release_attachment_ciphertext(attachment)
                            .map_err(core_error)
                    })
                    .await;
                    Err(error)
                }
            }
        }
        None => Ok(OpenMediaView {
            state: "pending",
            url: None,
            media_type: None,
            byte_size: None,
        }),
    }
}

#[tauri::command]
pub(crate) async fn load_media(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<OpenMediaView> {
    let _operation = admit_update_operation(&state)?;
    request_attachment_download(window.clone(), state.clone(), id.clone()).await?;
    open_media(window, state, id).await
}

#[tauri::command]
pub(crate) async fn close_media(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    url: Option<String>,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&state)?;
    let attachment = AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let released_sessions = {
        let mut capabilities = state
            .media_capabilities
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let mut released_sessions = Vec::new();
        if let Some(url) = url {
            let token = media_capability_token(&url)
                .ok_or_else(|| BridgeError::new("invalid-request", "The media URL is invalid."))?;
            if capabilities.get(token).is_some_and(|capability| {
                capability.window_label == window.label() && capability.attachment_id == attachment
            }) {
                if let Some(capability) = capabilities.remove(token) {
                    released_sessions.push(capability.session);
                }
            }
        } else {
            let tokens: Vec<_> = capabilities
                .iter()
                .filter(|(_, capability)| {
                    capability.window_label == window.label()
                        && capability.attachment_id == attachment
                })
                .map(|(token, _)| token.clone())
                .collect();
            for token in tokens {
                if let Some(capability) = capabilities.remove(&token) {
                    released_sessions.push(capability.session);
                }
            }
        }
        released_sessions
    };
    for session in released_sessions {
        let active = state.session.lock().await;
        let current = !state.app_locked.load(Ordering::Acquire)
            && active.as_ref().is_some_and(|candidate| {
                !candidate.cancel.is_cancelled()
                    && !session.cancel.is_cancelled()
                    && Arc::ptr_eq(candidate, &session)
            });
        drop(active);
        if current {
            blocking(move || {
                session
                    .client
                    .release_attachment_ciphertext(attachment)
                    .map_err(core_error)
            })
            .await?;
        }
    }
    Ok(())
}

pub(crate) fn media_range(
    value: Option<&tauri::http::HeaderValue>,
    total: u64,
) -> Result<(u64, u64), ()> {
    if total == 0 {
        return Err(());
    }
    let Some(value) = value else {
        return Ok((0, total.saturating_sub(1)));
    };
    let value = value.to_str().map_err(|_| ())?;
    let range = value.strip_prefix("bytes=").ok_or(())?;
    if range.contains(',') {
        return Err(());
    }
    let (start, end) = range.split_once('-').ok_or(())?;
    if start.is_empty() {
        if end.is_empty() || !end.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(());
        }
        let suffix = end.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = total.saturating_sub(suffix);
        return Ok((start, (start + MAX_MEDIA_RANGE_BYTES - 1).min(total - 1)));
    }
    if !start.bytes().all(|byte| byte.is_ascii_digit())
        || (!end.is_empty() && !end.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(());
    }
    let start = start.parse::<u64>().map_err(|_| ())?;
    if start >= total {
        return Err(());
    }
    let end = if end.is_empty() {
        total - 1
    } else {
        end.parse::<u64>().map_err(|_| ())?.min(total - 1)
    };
    if end < start {
        return Err(());
    }
    Ok((start, end.min(start + MAX_MEDIA_RANGE_BYTES - 1)))
}

pub(crate) fn media_protocol_response<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    webview_label: String,
    request: tauri::http::Request<Vec<u8>>,
    admission: MediaReadPermit,
) -> tauri::http::Response<Vec<u8>> {
    media_protocol_response_for_state(&app.state::<AppState>(), &webview_label, request, admission)
}

pub(crate) fn media_protocol_response_for_state(
    state: &AppState,
    webview_label: &str,
    request: tauri::http::Request<Vec<u8>>,
    admission: MediaReadPermit,
) -> tauri::http::Response<Vec<u8>> {
    media_protocol_response_with_reader(
        state,
        webview_label,
        request,
        admission,
        |path, start, bytes| {
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(bytes)
        },
    )
}

pub(crate) fn media_protocol_response_with_reader<F>(
    state: &AppState,
    webview_label: &str,
    request: tauri::http::Request<Vec<u8>>,
    _admission: MediaReadPermit,
    read_range: F,
) -> tauri::http::Response<Vec<u8>>
where
    F: FnOnce(&std::path::Path, u64, &mut [u8]) -> std::io::Result<()>,
{
    let token = request
        .uri()
        .path()
        .strip_prefix('/')
        .filter(|value| !value.is_empty() && !value.contains('/'));
    let Some(token) = token else {
        return tauri::http::Response::builder()
            .status(404)
            .body(Vec::new())
            .unwrap();
    };
    if state.app_locked.load(Ordering::Acquire) {
        return tauri::http::Response::builder()
            .status(403)
            .body(Vec::new())
            .unwrap();
    }
    let (
        capability_session,
        capability_attachment,
        capability_window,
        capability_media_type,
        capability_bytes,
        capability_path,
    ) = {
        let capabilities = match state.media_capabilities.lock() {
            Ok(value) => value,
            Err(_) => {
                return tauri::http::Response::builder()
                    .status(503)
                    .body(Vec::new())
                    .unwrap();
            }
        };
        let Some(capability) = capabilities.get(token) else {
            return tauri::http::Response::builder()
                .status(404)
                .body(Vec::new())
                .unwrap();
        };
        (
            capability.session.clone(),
            capability.attachment_id,
            capability.window_label.clone(),
            capability.media_type.clone(),
            capability.plaintext_bytes,
            capability.plaintext.path().to_path_buf(),
        )
    };
    let active = tauri::async_runtime::block_on(state.session.lock());
    if !active.as_ref().is_some_and(|session| {
        !session.cancel.is_cancelled()
            && !capability_session.cancel.is_cancelled()
            && Arc::ptr_eq(session, &capability_session)
    }) || capability_window != webview_label
        || !(request.method() == tauri::http::Method::GET
            || request.method() == tauri::http::Method::HEAD)
    {
        return tauri::http::Response::builder()
            .status(403)
            .body(Vec::new())
            .unwrap();
    }
    drop(active);
    if capability_session
        .check_attachment_distribution(capability_attachment)
        .is_err()
    {
        return tauri::http::Response::builder()
            .status(403)
            .body(Vec::new())
            .unwrap();
    }
    let had_range = request.headers().contains_key(tauri::http::header::RANGE);
    if !had_range && capability_bytes > MAX_INLINE_MEDIA_BYTES {
        return tauri::http::Response::builder()
            .status(413)
            .header(tauri::http::header::CACHE_CONTROL, "no-store")
            .body(Vec::new())
            .unwrap();
    }
    if request
        .headers()
        .get_all(tauri::http::header::RANGE)
        .iter()
        .count()
        != 1
        && request.headers().contains_key(tauri::http::header::RANGE)
    {
        return tauri::http::Response::builder()
            .status(416)
            .body(Vec::new())
            .unwrap();
    }
    let (start, end) = match media_range(
        request.headers().get(tauri::http::header::RANGE),
        capability_bytes,
    ) {
        Ok(range) => range,
        Err(()) => {
            return tauri::http::Response::builder()
                .status(416)
                .header(
                    tauri::http::header::CONTENT_RANGE,
                    format!("bytes */{capability_bytes}"),
                )
                .body(Vec::new())
                .unwrap();
        }
    };
    let length = usize::try_from(end - start + 1).unwrap_or(0);
    let mut bytes = Vec::new();
    if request.method() == tauri::http::Method::GET {
        bytes.resize(length, 0);
        if read_range(&capability_path, start, &mut bytes).is_err() {
            return tauri::http::Response::builder()
                .status(404)
                .body(Vec::new())
                .unwrap();
        }
    }
    let media_allowed = capability_session
        .check_attachment_distribution(capability_attachment)
        .is_ok();
    let active = tauri::async_runtime::block_on(state.session.lock());
    if state.app_locked.load(Ordering::Acquire)
        || !media_allowed
        || !active.as_ref().is_some_and(|session| {
            !session.cancel.is_cancelled()
                && !capability_session.cancel.is_cancelled()
                && Arc::ptr_eq(session, &capability_session)
        })
    {
        return tauri::http::Response::builder()
            .status(403)
            .body(Vec::new())
            .unwrap();
    }
    let partial = had_range || start != 0 || end + 1 != capability_bytes;
    let mut response = tauri::http::Response::builder()
        .status(if partial { 206 } else { 200 })
        .header(tauri::http::header::CONTENT_TYPE, &capability_media_type)
        .header(tauri::http::header::ACCEPT_RANGES, "bytes")
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header(
            tauri::http::header::CONTENT_LENGTH,
            if request.method() == tauri::http::Method::HEAD {
                length
            } else {
                bytes.len()
            },
        );
    if partial {
        response = response.header(
            tauri::http::header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{capability_bytes}"),
        );
    }
    response.body(bytes).unwrap()
}

#[cfg(test)]
mod media_protocol_tests {
    use super::{
        inline_media_type, media_protocol_response_for_state, media_protocol_response_with_reader,
        media_range, release_media_capabilities, store_media_capability,
        take_window_media_capabilities, AppState, MediaReadBudget, MAX_MEDIA_RANGE_BYTES,
        MAX_OPEN_MEDIA_CAPABILITIES,
    };
    use crate::{secure_store::MemoryStore, tests};
    use peppy_client_core::AttachmentId;
    use std::{
        fs,
        sync::{mpsc, Arc},
        time::Duration,
    };
    use tauri::http::{HeaderValue, Method, Request, StatusCode};

    struct ProtocolHarness {
        _fixture: tests::Fixture,
        state: Arc<AppState>,
        session: Arc<crate::session::Session>,
        attachment: AttachmentId,
        token: String,
    }

    impl ProtocolHarness {
        fn new(bytes: &[u8]) -> Self {
            Self::with_media_type(bytes, "image/png", "protocol-media.png")
        }

        fn with_media_type(bytes: &[u8], media_type: &str, name: &str) -> Self {
            Self::with_distribution(
                bytes,
                media_type,
                name,
                crate::distribution::Distribution::Direct,
            )
        }

        fn with_distribution(
            bytes: &[u8],
            media_type: &str,
            name: &str,
            distribution: crate::distribution::Distribution,
        ) -> Self {
            let fixture = tests::fixture_at("http://127.0.0.1:9");
            let mut session = tests::open(&fixture, &fixture.binding, &[]);
            session.distribution = distribution;
            let session = Arc::new(session);
            session
                .client
                .unlock(&fixture.profile, &fixture.header, tests::PHRASE)
                .unwrap();
            let source = fixture.dir.path().join(name);
            fs::write(&source, bytes).unwrap();
            let info = session
                .client
                .prepare_attachment(&source, media_type, name)
                .unwrap();
            session
                .client
                .retain_attachment_ciphertext(info.attachment_id)
                .unwrap();
            let plaintext = session
                .client
                .open_native_plaintext(info.attachment_id)
                .unwrap();
            let state = Arc::new(AppState::new(
                fixture.dir.path().to_path_buf(),
                Arc::new(MemoryStore::default()),
                tests::noop(),
            ));
            state
                .app_locked
                .store(false, std::sync::atomic::Ordering::Release);
            tauri::async_runtime::block_on(async {
                *state.session.lock().await = Some(session.clone());
            });
            let (view, evicted) =
                store_media_capability(&state, session.clone(), "main", info.clone(), plaintext)
                    .unwrap();
            assert!(evicted.is_empty());
            let token = super::media_capability_token(view.url.as_deref().unwrap())
                .unwrap()
                .to_owned();
            Self {
                _fixture: fixture,
                state,
                session,
                attachment: info.attachment_id,
                token,
            }
        }

        fn request(&self, method: Method, range: Option<&str>) -> Request<Vec<u8>> {
            let mut request = Request::builder()
                .method(method)
                .uri(format!("/{}", self.token));
            if let Some(range) = range {
                request = request.header(tauri::http::header::RANGE, range);
            }
            request.body(Vec::new()).unwrap()
        }

        fn respond(&self, method: Method, range: Option<&str>) -> tauri::http::Response<Vec<u8>> {
            let admission = self
                .state
                .media_read_budget
                .try_acquire()
                .expect("request admitted");
            media_protocol_response_for_state(
                &self.state,
                "main",
                self.request(method, range),
                admission,
            )
        }

        fn add_capability(
            &self,
            name: &str,
            bytes: &[u8],
            window_label: &str,
        ) -> (
            AttachmentId,
            String,
            Vec<(Arc<crate::session::Session>, AttachmentId)>,
        ) {
            let source = self._fixture.dir.path().join(name);
            fs::write(&source, bytes).unwrap();
            let info = self
                .session
                .client
                .prepare_attachment(&source, "image/png", name)
                .unwrap();
            self.session
                .client
                .retain_attachment_ciphertext(info.attachment_id)
                .unwrap();
            let plaintext = self
                .session
                .client
                .open_native_plaintext(info.attachment_id)
                .unwrap();
            let attachment = info.attachment_id;
            let (view, evicted) = store_media_capability(
                &self.state,
                self.session.clone(),
                window_label,
                info,
                plaintext,
            )
            .unwrap();
            let token = super::media_capability_token(view.url.as_deref().unwrap())
                .unwrap()
                .to_owned();
            (attachment, token, evicted)
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_heic_and_heif_capabilities_preserve_original_bytes_and_mime() {
        for (media_type, name, bytes) in [
            (
                "image/heic",
                "original.heic",
                b"deterministic-heic" as &[u8],
            ),
            ("image/heif", "original.heif", b"deterministic-heif"),
        ] {
            let harness = ProtocolHarness::with_media_type(bytes, media_type, name);
            let response = harness.respond(Method::GET, None);
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.body(), bytes);
            assert_eq!(
                response.headers()[tauri::http::header::CONTENT_TYPE],
                media_type
            );
        }
    }

    #[test]
    fn inline_media_types_reject_html_and_svg() {
        assert_eq!(inline_media_type("text/html"), None);
        assert_eq!(inline_media_type("image/svg+xml"), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_rejects_heic_and_heif() {
        assert_eq!(inline_media_type("image/heic"), None);
        assert_eq!(inline_media_type("image/heif"), None);
    }

    #[test]
    fn app_store_media_capability_rechecks_network_attachment() {
        use crate::tests::network_session::conversation;
        use peppy_client_core::{DeviceId, NetworkSeed};

        let harness = ProtocolHarness::with_distribution(
            b"carrier",
            "image/png",
            "carrier.png",
            crate::distribution::Distribution::AppStore,
        );
        assert_eq!(harness.respond(Method::GET, None).status(), StatusCode::OK);
        let conv = conversation("cap", "Hidden", 1);
        let mut seed = NetworkSeed::register(
            &harness.session.client,
            DeviceId::new(),
            vec!["whatsapp".into()],
        )
        .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let network = seed
            .available_attachment(&conv, "m1", "image/png", b"private")
            .unwrap();
        let info = harness.session.client.attachment_info(network).unwrap();
        harness
            .session
            .client
            .retain_attachment_ciphertext(network)
            .unwrap();
        let plaintext = harness
            .session
            .client
            .open_native_plaintext(network)
            .unwrap();
        let (view, evicted) = store_media_capability(
            &harness.state,
            harness.session.clone(),
            "main",
            info,
            plaintext,
        )
        .unwrap();
        assert!(evicted.is_empty());
        let token = super::media_capability_token(view.url.as_deref().unwrap()).unwrap();
        let request = Request::builder()
            .method(Method::GET)
            .uri(format!("/{token}"))
            .body(Vec::new())
            .unwrap();
        let admission = harness.state.media_read_budget.try_acquire().unwrap();
        let response =
            media_protocol_response_for_state(&harness.state, "main", request, admission);
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.body().is_empty());
    }

    #[test]
    fn valid_get_completes_without_relocking_its_session_guard() {
        let harness = ProtocolHarness::new(b"0123456789");
        let state = harness.state.clone();
        let request = harness.request(Method::GET, None);
        let admission = state.media_read_budget.try_acquire().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            sender
                .send(media_protocol_response_for_state(
                    &state, "main", request, admission,
                ))
                .unwrap();
        });

        let response = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("valid GET deadlocked while reacquiring the session mutex");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.body(), b"0123456789");
    }

    #[test]
    fn get_and_head_return_expected_bodies_and_security_headers() {
        let harness = ProtocolHarness::new(b"0123456789");

        let get = harness.respond(Method::GET, None);
        assert_eq!(get.status(), StatusCode::OK);
        assert_eq!(get.body(), b"0123456789");
        assert_eq!(
            get.headers()[tauri::http::header::CONTENT_TYPE],
            "image/png"
        );
        assert_eq!(get.headers()[tauri::http::header::CONTENT_LENGTH], "10");
        assert_eq!(get.headers()[tauri::http::header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            get.headers()[tauri::http::header::CACHE_CONTROL],
            "no-store"
        );
        assert_eq!(get.headers()["X-Content-Type-Options"], "nosniff");

        let head = harness.respond(Method::HEAD, None);
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(head.headers()[tauri::http::header::CONTENT_LENGTH], "10");
        assert_eq!(
            head.headers()[tauri::http::header::CONTENT_TYPE],
            "image/png"
        );
    }

    #[test]
    fn valid_and_invalid_ranges_return_206_and_416() {
        let harness = ProtocolHarness::new(b"0123456789");

        let partial = harness.respond(Method::GET, Some("bytes=2-5"));
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.body(), b"2345");
        assert_eq!(partial.headers()[tauri::http::header::CONTENT_LENGTH], "4");
        assert_eq!(
            partial.headers()[tauri::http::header::CONTENT_RANGE],
            "bytes 2-5/10"
        );

        let invalid = harness.respond(Method::GET, Some("bytes=10-11"));
        assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert!(invalid.body().is_empty());
        assert_eq!(
            invalid.headers()[tauri::http::header::CONTENT_RANGE],
            "bytes */10"
        );
    }

    #[test]
    fn token_window_method_lock_and_session_checks_fail_closed() {
        let harness = ProtocolHarness::new(b"0123456789");
        let respond = |path: &str, window: &str, method: Method| {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Vec::new())
                .unwrap();
            let admission = harness.state.media_read_budget.try_acquire().unwrap();
            media_protocol_response_for_state(&harness.state, window, request, admission)
        };

        assert_eq!(respond("/wrong-token", "main", Method::GET).status(), 404);
        assert_eq!(
            respond(&format!("/{}", harness.token), "other", Method::GET).status(),
            403
        );
        assert_eq!(
            respond(&format!("/{}", harness.token), "main", Method::POST).status(),
            403
        );

        harness
            .state
            .app_locked
            .store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            respond(&format!("/{}", harness.token), "main", Method::GET).status(),
            403
        );
        harness
            .state
            .app_locked
            .store(false, std::sync::atomic::Ordering::Release);

        let replacement = Arc::new(tests::open(
            &harness._fixture,
            &harness._fixture.binding,
            &[],
        ));
        tauri::async_runtime::block_on(async {
            *harness.state.session.lock().await = Some(replacement);
        });
        assert_eq!(
            respond(&format!("/{}", harness.token), "main", Method::GET).status(),
            403
        );
    }

    #[test]
    fn a_contended_session_lock_waits_instead_of_returning_busy_503() {
        let harness = ProtocolHarness::new(b"0123456789");
        let state = harness.state.clone();
        let request = harness.request(Method::GET, None);
        let admission = state.media_read_budget.try_acquire().unwrap();
        let guard = tauri::async_runtime::block_on(state.session.lock());
        let (sender, receiver) = mpsc::channel();
        let request_state = state.clone();
        std::thread::spawn(move || {
            sender
                .send(media_protocol_response_for_state(
                    &request_state,
                    "main",
                    request,
                    admission,
                ))
                .unwrap();
        });
        drop(guard);

        let response = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("handler did not resume after the session lock was released");
        assert_eq!(response.status(), StatusCode::OK);
        assert_ne!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn session_replacement_during_read_is_rejected_after_io() {
        let harness = ProtocolHarness::new(b"0123456789");
        let state = harness.state.clone();
        let request = harness.request(Method::GET, None);
        let admission = state.media_read_budget.try_acquire().unwrap();
        let (read_started_sender, read_started_receiver) = mpsc::channel();
        let (continue_sender, continue_receiver) = mpsc::channel();
        let (response_sender, response_receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let response = media_protocol_response_with_reader(
                &state,
                "main",
                request,
                admission,
                move |_path, _start, bytes| {
                    read_started_sender.send(()).unwrap();
                    continue_receiver.recv().unwrap();
                    bytes.copy_from_slice(b"0123456789");
                    Ok(())
                },
            );
            response_sender.send(response).unwrap();
        });
        read_started_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("read hook was not reached");

        let replacement = Arc::new(tests::open(
            &harness._fixture,
            &harness._fixture.binding,
            &[],
        ));
        tauri::async_runtime::block_on(async {
            *harness.state.session.lock().await = Some(replacement);
        });
        continue_sender.send(()).unwrap();

        let response = response_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("post-read session validation did not complete");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.body().is_empty());
    }

    #[test]
    fn cancelled_retained_session_cannot_serve_media() {
        let harness = ProtocolHarness::new(b"retiring");
        assert_eq!(harness.respond(Method::GET, None).status(), StatusCode::OK);

        harness.session.cancel.cancel();

        assert_eq!(
            harness.respond(Method::GET, None).status(),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn removed_binding_revokes_media_even_when_the_old_session_is_still_draining() {
        let mut harness = ProtocolHarness::new(b"retiring");
        Arc::get_mut(&mut harness.state)
            .expect("the harness owns its state")
            .session_drain_timeout = Duration::from_millis(20);
        assert_eq!(
            harness.respond(Method::GET, None).status(),
            StatusCode::OK,
            "the token is valid before the binding is removed"
        );
        let (release_worker, worker_released) = tokio::sync::oneshot::channel::<()>();
        tauri::async_runtime::block_on(async {
            harness.session.track_worker(tokio::spawn(async move {
                let _ = worker_released.await;
            }));
        });

        // The harness root has no configuration, so no binding is active.
        let opened = tauri::async_runtime::block_on(harness.state.session()).unwrap();

        assert!(opened.is_none());
        assert_eq!(
            harness.respond(Method::GET, None).status(),
            StatusCode::NOT_FOUND
        );
        tauri::async_runtime::block_on(async {
            let retained = harness.state.session.lock().await.clone();
            let retained = retained.expect("a draining session keeps its slot");
            assert!(Arc::ptr_eq(&retained, &harness.session));
            assert!(retained.cancel.is_cancelled());
        });

        release_worker.send(()).unwrap();
        assert!(tauri::async_runtime::block_on(harness.state.session())
            .unwrap()
            .is_none());
        assert!(tauri::async_runtime::block_on(harness.state.session.lock()).is_none());
    }

    #[test]
    fn capacity_eviction_and_window_teardown_release_core_leases() {
        let harness = ProtocolHarness::new(b"first");
        let (window_attachment, window_token, evicted) =
            harness.add_capability("window.png", b"window", "composer-test");
        assert!(evicted.is_empty());

        let removed = take_window_media_capabilities(&harness.state, "composer-test");
        assert_eq!(removed.len(), 1);
        tauri::async_runtime::block_on(release_media_capabilities(&harness.state, removed));
        assert!(!harness
            .session
            .client
            .release_attachment_ciphertext(window_attachment)
            .unwrap());
        assert!(!harness
            .state
            .media_capabilities
            .lock()
            .unwrap()
            .contains_key(&window_token));

        let mut evicted = Vec::new();
        let mut latest = harness.attachment;
        for index in 1..=MAX_OPEN_MEDIA_CAPABILITIES {
            let (attachment, _token, released) =
                harness.add_capability(&format!("capacity-{index}.png"), &[index as u8], "main");
            latest = attachment;
            evicted.extend(released);
        }
        assert!(
            !evicted.is_empty(),
            "capacity must evict at least one token"
        );
        let evicted_ids: Vec<_> = evicted.iter().map(|(_, id)| *id).collect();
        tauri::async_runtime::block_on(release_media_capabilities(&harness.state, evicted));
        for attachment in evicted_ids {
            assert!(!harness
                .session
                .client
                .release_attachment_ciphertext(attachment)
                .unwrap());
        }
        assert!(harness
            .session
            .client
            .release_attachment_ciphertext(latest)
            .unwrap());
    }

    #[test]
    fn window_teardown_keeps_media_lease_while_update_restart_is_reserved() {
        let harness = ProtocolHarness::new(b"reserved");
        let reservation =
            tauri::async_runtime::block_on(harness.state.update_safety.reserve_async()).unwrap();

        tauri::async_runtime::block_on(release_media_capabilities(
            &harness.state,
            vec![(harness.session.clone(), harness.attachment)],
        ));
        assert!(harness
            .session
            .client
            .release_attachment_ciphertext(harness.attachment)
            .unwrap());

        harness
            .session
            .client
            .retain_attachment_ciphertext(harness.attachment)
            .unwrap();
        drop(reservation);
        tauri::async_runtime::block_on(release_media_capabilities(
            &harness.state,
            vec![(harness.session.clone(), harness.attachment)],
        ));
        assert!(!harness
            .session
            .client
            .release_attachment_ciphertext(harness.attachment)
            .unwrap());
    }

    #[test]
    fn accepts_video_ranges_and_rejects_ambiguous_or_invalid_ones() {
        assert_eq!(media_range(None, 10).unwrap(), (0, 9));
        assert_eq!(
            media_range(Some(&HeaderValue::from_static("bytes=2-5")), 10).unwrap(),
            (2, 5)
        );
        assert_eq!(
            media_range(Some(&HeaderValue::from_static("bytes=7-")), 10).unwrap(),
            (7, 9)
        );
        assert_eq!(
            media_range(Some(&HeaderValue::from_static("bytes=-3")), 10).unwrap(),
            (7, 9)
        );
        assert_eq!(
            media_range(Some(&HeaderValue::from_static("bytes=7-100")), 10).unwrap(),
            (7, 9)
        );
        assert!(media_range(Some(&HeaderValue::from_static("bytes=0-1,3-4")), 10).is_err());
        assert!(media_range(Some(&HeaderValue::from_static("bytes=10-11")), 10).is_err());
        let oversized = format!("bytes=0-{}", MAX_MEDIA_RANGE_BYTES);
        assert_eq!(
            media_range(
                Some(&HeaderValue::from_str(&oversized).unwrap()),
                MAX_MEDIA_RANGE_BYTES + 1
            )
            .unwrap(),
            (0, MAX_MEDIA_RANGE_BYTES - 1)
        );
    }

    #[test]
    fn protocol_admission_is_bounded_before_request_threads_are_created() {
        let budget = Arc::new(MediaReadBudget::new(1));
        let first = budget.try_acquire().expect("first request admitted");
        assert!(budget.try_acquire().is_none());
        drop(first);
        assert!(budget.try_acquire().is_some());
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct PublicCopyResponse {
    token: String,
    safe_name: String,
    #[serde(default)]
    expires_in_seconds: Option<u64>,
}

#[tauri::command]
pub(crate) async fn publish_attachment(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<Option<PublicCopyView>> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &id).await?;
    let attachment = AttachmentId::from_str(&id)
        .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
    let s = session.clone();
    let info = blocking(move || s.client.attachment_info(attachment).map_err(core_error)).await?;
    let retention = blocking({
        let session = session.clone();
        move || {
            session
                .client
                .attachment_retention_state(attachment)
                .map_err(core_error)
        }
    })
    .await?;
    if retention.remote == peppy_client_core::RemoteAttachmentState::RemovedByStoragePolicy {
        return Err(BridgeError::new(
            "attachment-removed",
            "This attachment was removed from hosted storage and cannot be republished.",
        ));
    }
    if !media::is_previewable(&info.media_type) || !info.state.is_local() {
        return Err(BridgeError::new(
            "public-copy-unsupported",
            "Only images available on this device can be shared as a public copy.",
        ));
    }
    let remote = blocking({
        let session = session.clone();
        move || {
            session
                .client
                .attachment_remote_object_id(attachment)
                .map_err(core_error)
        }
    })
    .await?
        .ok_or_else(|| {
            BridgeError::new(
                "public-copy-unavailable",
                "This image's server object is not known on this device yet; wait until it has finished sending or downloading.",
            )
        })?;
    // Decode/re-encode locally first so the confirmation names exactly what would be exposed.
    let prepared = prepare_public_copy(&session, attachment, &info.display_name).await?;
    let confirmed = dialogs::confirm(
        &app,
        "Create a public copy?",
        &public_copy_prompt(&info.display_name, &prepared),
        "Create public copy",
    )
    .await?;
    if !confirmed {
        return Ok(None);
    }
    let view = upload_public_copy(&session, attachment, &remote, prepared).await?;
    // The URL is shown to the person and returned to the UI; it is never logged.
    dialogs::inform(
        &app,
        "Public copy created",
        &format!("Anyone with this link can view the copy:\n{}", view.url),
    );
    Ok(Some(view))
}

pub struct PreparedPublicCopy {
    pub(crate) bytes: Vec<u8>,
    pub(crate) name: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// Native confirmation text naming the sanitized image and the derivative that would be public.
pub fn public_copy_prompt(display_name: &str, prepared: &PreparedPublicCopy) -> String {
    let shown: String = display_name
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    format!(
        "Share \"{shown}\" publicly?\n\nPeppy will upload a SEPARATE, server-readable copy named \"{}\" ({}×{} px, {} KiB, re-encoded with metadata removed). Anyone with the link can view it until it expires or is revoked. The private encrypted original is not changed.",
        prepared.name,
        prepared.width,
        prepared.height,
        prepared.bytes.len().div_ceil(1024)
    )
}

/// Re-encodes the verified local plaintext into a metadata-free derivative (no network).
pub(crate) async fn prepare_public_copy(
    session: &Arc<Session>,
    attachment: AttachmentId,
    display_name: &str,
) -> BridgeResult<PreparedPublicCopy> {
    let s = session.clone();
    let public = blocking(move || {
        s.check_attachment_distribution(attachment)?;
        let file = s
            .client
            .open_native_plaintext(attachment)
            .map_err(core_error)?;
        let bytes = media::read_capped(file.path()).ok_or_else(|| {
            BridgeError::new(
                "public-copy-too-large",
                "The image is too large for a public copy.",
            )
        })?;
        drop(file);
        media::reencode_public(&bytes)
    })
    .await?;
    Ok(PreparedPublicCopy {
        name: media::public_name(display_name, public.extension),
        width: public.width,
        height: public.height,
        bytes: public.bytes,
    })
}

/// Uploads a prepared derivative. Callers must already hold explicit native user confirmation.
pub(crate) async fn upload_public_copy(
    session: &Arc<Session>,
    attachment: AttachmentId,
    remote: &str,
    prepared: PreparedPublicCopy,
) -> BridgeResult<PublicCopyView> {
    if !session.networks_shown() {
        let session = session.clone();
        blocking(move || session.check_attachment_distribution(attachment)).await?;
    }
    let response: PublicCopyResponse = match session
        .api
        .post_public_copy(
            &format!("/v1/attachments/{remote}/public-copies"),
            &prepared.name,
            prepared.bytes,
        )
        .await
    {
        Ok(response) => response,
        Err(error) if sync::is_storage_policy_removal(&error) => {
            sync::record_storage_policy_removal(session, attachment)
                .await
                .map_err(|failure| match failure {
                    sync::Failure::Net(error) => BridgeError::from(error),
                    sync::Failure::Permanent(error) => error,
                })?;
            return Err(BridgeError::new(
                "attachment-removed",
                "This attachment was removed from hosted storage and cannot be republished.",
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let safe = |value: &str, extra: &[char]| {
        !value.is_empty()
            && value.len() <= 128
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
    };
    if !safe(&response.token, &['-', '_']) || !safe(&response.safe_name, &['-', '_', '.']) {
        return Err(net::NetError::Invalid.into());
    }
    let url = format!(
        "{}/file/mms-usercontent/{}/{}",
        session.api.origin(),
        response.token,
        response.safe_name
    );
    Ok(PublicCopyView {
        url,
        expires_in_seconds: response.expires_in_seconds.unwrap_or(0),
    })
}

/// Test helper: prepare + upload (confirmation is the caller's responsibility).
#[cfg(test)]
pub(crate) async fn create_public_copy(
    session: &Arc<Session>,
    attachment: AttachmentId,
    display_name: &str,
    remote: &str,
) -> BridgeResult<PublicCopyView> {
    let prepared = prepare_public_copy(session, attachment, display_name).await?;
    upload_public_copy(session, attachment, remote, prepared).await
}
