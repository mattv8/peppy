//! Contact IPC: a whitelist adapter between the webview's camelCase contact DTOs and the
//! client-core contact JSON API.
//!
//! * Views copy only named, displayable fields. Provider identity, photo descriptors, file keys,
//!   attachment IDs and filesystem paths never reach the webview; photos arrive as re-encoded
//!   data URLs.
//! * Edits become core `ContactEditRequest`s addressed to the book's owner device. The desktop
//!   never owns a book, so an accepted edit is only `pending` (with its request ID) until the
//!   owner's result reaches the local ledger, which `list_edits` reads. Nothing here reports an
//!   apply early, and an issued request cannot be withdrawn.
//! * View field IDs are preserved so list patches address existing items, and the original
//!   values (`expectedOld`) become `expected_old` so the owner can merge a stale base safely.
use crate::{
    error::{core_error, BridgeError, BridgeResult},
    fsutil, media,
    session::Session,
};
use peppy_client_core::{AttachmentId, Client, Error as CoreError};
use peppy_desktop_api::contacts as shared;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

impl From<peppy_desktop_api::ContactError> for BridgeError {
    fn from(error: peppy_desktop_api::ContactError) -> Self {
        match error {
            peppy_desktop_api::ContactError::Ui { code, message } => {
                BridgeError::new(code, message)
            }
            peppy_desktop_api::ContactError::Core(error) => core_error(error),
        }
    }
}

const MAX_AVATAR_BYTES: u64 = 64 * 1024;
const AVATAR_EDGE: u32 = 128;
const AVATAR_MAX_BYTES: usize = 16 * 1024;
const AVATAR_BUDGET: usize = 64;
const CROP_SOURCE_EDGE: u32 = 1024;
const PHOTO_STAGING_DIR: &str = "contact-photo-staging";
const STAGING_MAX_AGE: Duration = Duration::from_secs(10 * 60);

fn invalid(message: &'static str) -> BridgeError {
    BridgeError::new("invalid-contact-edit", message)
}

fn parse_core(result: Result<String, CoreError>) -> BridgeResult<Value> {
    serde_json::from_str(&result.map_err(core_error)?).map_err(|_| BridgeError::host_state())
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn valid_id(value: &str) -> bool {
    shared::valid_id(value)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    shared::str_field(value, key)
}

fn required_id(input: &Value, key: &str) -> BridgeResult<String> {
    shared::required_id(input, key).map_err(BridgeError::from)
}

fn core_books(client: &Client) -> BridgeResult<Vec<Value>> {
    let raw = parse_core(client.list_contact_books_json())?;
    match raw.get("books") {
        Some(Value::Array(books)) => Ok(books.clone()),
        _ => Err(BridgeError::host_state()),
    }
}

fn find_book(client: &Client, book_id: &str) -> BridgeResult<Value> {
    core_books(client)?
        .into_iter()
        .find(|book| str_field(book, "id") == Some(book_id))
        .ok_or_else(|| BridgeError::new("not-found", "The contact book was not found."))
}

pub fn list_books(session: &Session) -> BridgeResult<Vec<Value>> {
    let own = session.binding.device_id.as_str();
    let pending = shared::pending_counts(&list_edits_for(&session.client, own, None)?);
    let device_names = session
        .gateways()
        .0
        .into_iter()
        .map(|gateway| (gateway.id, gateway.name))
        .collect::<HashMap<_, _>>();
    let revoked = session.revoked_devices();
    Ok(shared::book_list_view(
        &core_books(&session.client)?,
        own,
        &device_names,
        &pending,
        &revoked,
    ))
}

pub fn request_sync(session: &Session, book_id: &str) -> BridgeResult<Value> {
    if !valid_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    let book = find_book(&session.client, book_id)?;
    if str_field(&book, "owner_device_id").is_some_and(|id| session.revoked_devices().contains(id))
    {
        return Err(BridgeError::new(
            "source_revoked",
            "This book's source device was removed.",
        ));
    }
    let status = parse_core(
        session
            .client
            .request_contact_sync(&json!({"book_id": book_id}).to_string()),
    )?;
    session.request_work();
    session.notify();
    Ok(status)
}

pub fn sync_request_status(session: &Session, book_id: &str) -> BridgeResult<Value> {
    if !valid_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    parse_core(
        session
            .client
            .contact_sync_request_status(&json!({"book_id": book_id}).to_string()),
    )
}

pub fn forget_book(session: &Session, book_id: &str) -> BridgeResult<()> {
    if !valid_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    parse_core(
        session
            .client
            .forget_contact_book(&json!({"book_id": book_id}).to_string()),
    )?;
    session.notify();
    Ok(())
}

/// Deletion is queued locally and may be uploaded after reconnecting.
/// Core input for deletion of a non-replaced retired book or a removed device's book. Both trusted
/// facts come from the host, never the renderer: the revoked roster and whether every row through
/// the server head is applied.
fn delete_book_input(book_id: &str, revoked: &HashSet<String>, sync_current: bool) -> Value {
    json!({
        "book_id": book_id,
        "revoked_device_ids": revoked,
        "sync_current": sync_current,
    })
}

pub fn delete_book(session: &Session, book_id: &str) -> BridgeResult<Value> {
    if !valid_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    if !session.connected() {
        return Err(peppy_desktop_api::contact_error::delete_book_offline().into());
    }
    let input = delete_book_input(book_id, &session.revoked_devices(), session.sync_current()?);
    let raw = session
        .client
        .delete_contact_book(&input.to_string())
        .map_err(peppy_desktop_api::contact_error::delete_book_error)
        .map_err(BridgeError::from)?;
    let result: Value = serde_json::from_str(&raw).map_err(|_| BridgeError::host_state())?;
    let id = result
        .get("book_id")
        .and_then(Value::as_str)
        .ok_or_else(BridgeError::host_state)?;
    let contacts = result
        .get("contacts")
        .and_then(Value::as_u64)
        .ok_or_else(BridgeError::host_state)?;
    session.notify();
    Ok(json!({"bookId": id, "contacts": contacts}))
}

pub fn set_book_lookup(session: &Session, book_id: &str, enabled: bool) -> BridgeResult<()> {
    if !shared::name_lookup_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    parse_core(session.client.set_contact_book_lookup_json(
        &json!({"book_id": book_id, "enabled": enabled}).to_string(),
    ))?;
    session.notify();
    Ok(())
}

pub fn name_candidates(
    session: &Session,
    address: &str,
    source: Option<&str>,
) -> BridgeResult<Value> {
    let input = shared::name_lookup_input(address, source)?;
    let raw = parse_core(
        session
            .client
            .contact_name_candidates_json(&input.to_string()),
    )?;
    Ok(shared::name_candidates_view(&raw))
}

pub fn set_name_pin(
    session: &Session,
    address: &str,
    source: Option<&str>,
    book_id: &str,
    contact_id: &str,
) -> BridgeResult<()> {
    if !shared::name_lookup_id(book_id) || !shared::name_lookup_id(contact_id) {
        return Err(invalid("The contact identifier is invalid."));
    }
    let mut input = shared::name_lookup_input(address, source)?;
    input["book_id"] = json!(book_id);
    input["contact_id"] = json!(contact_id);
    parse_core(session.client.set_contact_name_pin_json(&input.to_string()))?;
    session.notify();
    Ok(())
}

pub fn clear_name_pin(session: &Session, address: &str, source: Option<&str>) -> BridgeResult<()> {
    let input = shared::name_lookup_input(address, source)?;
    parse_core(
        session
            .client
            .clear_contact_name_pin_json(&input.to_string()),
    )?;
    session.notify();
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Contact views
// ---------------------------------------------------------------------------------------------

/// Decrypts a verified local contact photo into a small re-encoded JPEG data URL (at most
/// `AVATAR_MAX_BYTES`), cached per attachment in the session avatar cache, which the media
/// worker invalidates after downloads. Used for contact lists and display-only name resolution.
pub(crate) fn session_avatar(
    session: &Session,
    budget: &mut usize,
    id: AttachmentId,
) -> Option<String> {
    session.check_attachment_distribution(id).ok()?;
    let cached = session.cached_avatar(&id);
    if let Some(value) = cached {
        return value;
    }
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    let value = local_photo_bytes(session, id)
        .and_then(|bytes| media::avatar_data_url(&bytes, AVATAR_EDGE, AVATAR_MAX_BYTES));
    session.cache_avatar(id, value.clone());
    value
}

pub(crate) fn search_page_view(
    session: &Session,
    page: peppy_client_core::LocalSearchPage,
) -> BridgeResult<peppy_desktop_api::LocalSearchPageView> {
    let books = if page.items.iter().any(|hit| {
        matches!(
            hit,
            peppy_client_core::LocalSearchHit::Contact {
                book_label: None,
                ..
            }
        )
    }) {
        list_books(session).unwrap_or_default()
    } else {
        Vec::new()
    };
    let photos: Vec<_> = page
        .items
        .iter()
        .map(|hit| match hit {
            peppy_client_core::LocalSearchHit::Contact {
                photo_attachment_id,
                ..
            } => photo_attachment_id.clone(),
            _ => None,
        })
        .collect();
    let mut view = peppy_desktop_api::local_search_page_view(page);
    let mut budget = AVATAR_BUDGET;
    for (hit, photo) in view.items.iter_mut().zip(photos) {
        if let peppy_desktop_api::LocalSearchHitView::Contact {
            book_id,
            book_label,
            avatar_url,
            ..
        } = hit
        {
            if book_label.is_none() {
                *book_label = books
                    .iter()
                    .find(|book| str_field(book, "id") == Some(book_id.as_str()))
                    .and_then(|book| str_field(book, "deviceName"))
                    .map(str::to_owned);
            }
            *avatar_url = photo
                .and_then(|id| id.parse().ok())
                .and_then(|id| session_avatar(session, &mut budget, id));
        }
    }
    Ok(view)
}

/// Reads a verified local contact photo, rejecting data above the avatar budget.
pub(crate) fn local_photo_bytes(session: &Session, id: AttachmentId) -> Option<Vec<u8>> {
    session.check_attachment_distribution(id).ok()?;
    let file = session.client.open_native_plaintext(id).ok()?;
    let mut bytes = Vec::new();
    fs::File::open(file.path())
        .ok()?
        .take(MAX_AVATAR_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_AVATAR_BYTES).then_some(bytes)
}

/// One page (at most 200, core's cap) of a book's live contacts, starting at `offset`.
pub fn list_contacts(
    session: &Session,
    book_id: &str,
    query: Option<&str>,
    offset: Option<u32>,
    sort: Option<&Value>,
) -> BridgeResult<Vec<Value>> {
    if !valid_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    let query = query.unwrap_or("");
    if query.chars().count() > shared::MAX_TEXT {
        return Err(invalid("The contact search is too long."));
    }
    let sort = shared::list_sort(sort).map_err(BridgeError::from)?;
    let raw = parse_core(
        session.client.contact_book_view(
            &json!({
                "schema_version": 1,
                "book_id": book_id,
                "search": query,
                "limit": shared::PAGE_LIMIT,
                "offset": offset.unwrap_or(0),
                "sort": sort,
            })
            .to_string(),
        ),
    )?;
    contact_list_view(session, book_id, &raw)
}

pub fn list_contacts_page(
    session: &Session,
    book_id: &str,
    request: &Value,
) -> BridgeResult<Value> {
    let input = shared::contact_page_input(book_id, request).map_err(BridgeError::from)?;
    let raw = parse_core(session.client.contact_book_view(&input.to_string()))?;
    let contacts = contact_list_view(session, book_id, &raw)?;
    shared::contact_page_view(&raw, contacts).map_err(BridgeError::from)
}

fn contact_list_view(session: &Session, book_id: &str, raw: &Value) -> BridgeResult<Vec<Value>> {
    let contacts = raw
        .get("contacts")
        .and_then(Value::as_array)
        .ok_or_else(BridgeError::host_state)?;
    let badges = shared::contact_badges(
        &list_edits_for(&session.client, &session.binding.device_id, Some(book_id))?,
        now_seconds(),
    );
    let mut budget = AVATAR_BUDGET;
    let mut avatar = |id: AttachmentId| session_avatar(session, &mut budget, id);
    Ok(contacts
        .iter()
        .filter_map(|contact| {
            let mut view = shared::contact_view(contact, book_id, &mut avatar)?;
            if let Some(edit) = str_field(&view, "id").and_then(|id| badges.get(id)) {
                shared::apply_badge(&mut view, edit);
            }
            Some(view)
        })
        .collect())
}

pub fn restorable(session: &Session, book_id: &str) -> BridgeResult<Vec<Value>> {
    if !valid_id(book_id) {
        return Err(invalid("The contact book is invalid."));
    }
    let raw = parse_core(
        session
            .client
            .list_restorable_contacts_json(&json!({"book_id": book_id}).to_string()),
    )?;
    let contacts = raw
        .get("contacts")
        .and_then(Value::as_array)
        .ok_or_else(BridgeError::host_state)?;
    let mut budget = AVATAR_BUDGET;
    Ok(contacts
        .iter()
        .filter_map(|contact| {
            shared::restorable_view(contact, book_id, &mut |id| {
                session_avatar(session, &mut budget, id)
            })
        })
        .collect())
}

/// Asks the book owner to recreate a retained tombstone (core `restore_contact_json`). The result
/// is a pending request like any other edit; only the owner's result makes it applied.
pub fn restore(session: &Session, book_id: &str, contact_id: &str) -> BridgeResult<Value> {
    if !valid_id(book_id) || !valid_id(contact_id) {
        return Err(invalid("The contact is invalid."));
    }
    let book = find_book(&session.client, book_id)?;
    if !shared::capabilities(&book, &session.binding.device_id).can_restore {
        return Err(BridgeError::new(
            "contact-book-read-only",
            "This contact book does not accept changes from this computer.",
        ));
    }
    let result =
        parse_core(session.client.restore_contact_json(
            &json!({"book_id": book_id, "contact_id": contact_id}).to_string(),
        ))?;
    let request_id = str_field(&result, "request_id").ok_or_else(BridgeError::host_state)?;
    session.request_work();
    session.notify();
    Ok(json!({"state": "pending", "requestId": request_id}))
}

// ---------------------------------------------------------------------------------------------
// Edit status (requester ledger)
// ---------------------------------------------------------------------------------------------

fn list_edits_for(
    client: &Client,
    own_device: &str,
    book_id: Option<&str>,
) -> BridgeResult<Vec<Value>> {
    let raw = parse_core(client.list_contact_requests_json(
        &json!({"schema_version": 1, "requester": own_device}).to_string(),
    ))?;
    shared::requester_ledger_view(&raw, book_id, now_seconds()).map_err(BridgeError::from)
}

pub fn list_edits(session: &Session, book_id: Option<&str>) -> BridgeResult<Vec<Value>> {
    list_edits_for(&session.client, &session.binding.device_id, book_id)
}

fn photo_error() -> BridgeError {
    BridgeError::from(shared::photo_error())
}

fn is_photo_format(bytes: &[u8]) -> bool {
    shared::is_photo_format(bytes)
}

/// Removes the staged plaintext when dropped, including on early returns and panics.
struct Staged(PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Private staging directory inside the binding's data directory. Leftovers from a crash are
/// purged once they are older than a few minutes.
fn staging_dir(data_dir: &Path) -> BridgeResult<PathBuf> {
    let dir = data_dir.join(PHOTO_STAGING_DIR);
    fs::create_dir_all(&dir).map_err(|_| {
        BridgeError::new(
            "attachment-local",
            "Local attachment storage is unavailable.",
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > STAGING_MAX_AGE);
            if stale {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(dir)
}

/// Normalizes the user's cropped image through core (`prepare_contact_photo`: re-encoded 256×256
/// JPEG, metadata stripped, encrypted into the media store) and returns the local attachment ID.
/// The plaintext exists only as a 0600 file in the private staging directory for the call.
pub fn prepare_photo(client: &Client, data_dir: &Path, bytes: &[u8]) -> BridgeResult<AttachmentId> {
    let staged =
        Staged(staging_dir(data_dir)?.join(format!("{}.img", uuid::Uuid::new_v4().simple())));
    fsutil::write_private_atomic(&staged.0, bytes).map_err(|_| {
        BridgeError::new(
            "attachment-local",
            "Local attachment storage is unavailable.",
        )
    })?;
    let info = client
        .prepare_contact_photo(&staged.0)
        .map_err(|error| match error {
            CoreError::InvalidRequest(_) => photo_error(),
            other => core_error(other),
        })?;
    Ok(info.attachment_id)
}

/// Natively picked image re-encoded for the webview cropper (bounded, metadata-free PNG).
pub fn photo_source(path: &Path) -> BridgeResult<Value> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| {
            file.take(shared::MAX_PHOTO_SOURCE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| photo_error())?;
    if bytes.len() > shared::MAX_PHOTO_SOURCE_BYTES || !is_photo_format(&bytes) {
        return Err(photo_error());
    }
    let (data_url, width, height) =
        media::thumbnail_data_url(&bytes, CROP_SOURCE_EDGE).ok_or_else(photo_error)?;
    Ok(json!({"dataUrl": data_url, "naturalWidth": width, "naturalHeight": height}))
}

// ---------------------------------------------------------------------------------------------
// Submit
// ---------------------------------------------------------------------------------------------

/// Validates and sends one edit request. Returns `{state:"pending", requestId}`; the owner's
/// decision arrives later through the ledger (`list_edits`).
pub fn submit_with(
    client: &Client,
    data_dir: &Path,
    own_device: &str,
    input: &Value,
) -> BridgeResult<Value> {
    let book_id = required_id(input, "targetBookId")?;
    let book = find_book(client, &book_id)?;
    shared::submit_with(
        input,
        &book,
        own_device,
        |bytes| prepare_photo(client, data_dir, bytes),
        |request| parse_core(client.request_contact_edit(&request.to_string())),
        |id| {
            let _ = client.discard_unreferenced_attachment(id);
        },
    )
}

pub fn submit(session: &Session, input: &Value) -> BridgeResult<Value> {
    let outcome = submit_with(
        &session.client,
        &session.data_dir,
        &session.binding.device_id,
        input,
    )?;
    session.request_work();
    session.notify();
    Ok(outcome)
}

// ---------------------------------------------------------------------------------------------
// Display-only resolution, recipient discovery and repair
// ---------------------------------------------------------------------------------------------

/// Avatars attached to one snapshot (decrypts are cached, so this bounds snapshot size).
const SNAPSHOT_AVATARS: usize = 64;
pub use shared::Resolved;

/// Resolves phone-number addresses through core's bounded projection, preferring the given
/// source device's book. Unresolved numbers are absent (shown raw); ambiguous numbers may
/// still have a name-only result. Failures (for example a locked vault) resolve nothing.
pub fn resolve_addresses(
    client: &Client,
    addresses: &[(String, Option<String>)],
) -> HashMap<String, Resolved> {
    resolve_addresses_and_conflicts(client, addresses).0
}

fn resolve_addresses_and_conflicts(
    client: &Client,
    addresses: &[(String, Option<String>)],
) -> (HashMap<String, Resolved>, Vec<String>) {
    let mut out = HashMap::new();
    let mut seen_conflicts = std::collections::HashSet::new();
    let mut conflicts = Vec::new();
    for (source, list) in shared::resolution_candidates(addresses) {
        for batch in list.chunks(shared::RESOLVE_ADDRESS_BATCH) {
            let mut input = json!({"addresses": batch});
            if let Some(source) = source {
                input["source_device_id"] = json!(source);
            }
            let Ok(raw) = parse_core(client.resolve_contact_addresses_json(&input.to_string()))
            else {
                return (out, conflicts);
            };
            for address in shared::name_conflicts_view(&raw) {
                if seen_conflicts.insert(address.clone())
                    && conflicts.len() < shared::MAX_RESOLVED_ADDRESSES
                {
                    conflicts.push(address);
                }
            }
            for (address, contact) in shared::resolved_addresses_view(&raw) {
                out.entry(address).or_insert(contact);
            }
        }
    }
    (out, conflicts)
}

/// Contact data carried in each UI snapshot. Every part is optional display data.
#[derive(Default)]
pub struct SnapshotContacts {
    pub resolution: Option<Map<String, Value>>,
    pub name_conflicts: Option<Vec<String>>,
    pub books: Option<Vec<Value>>,
    pub pending_count: Option<u64>,
    pub sync: Option<Value>,
    pub deferred_avatar: bool,
}

fn resolve_contact_avatar(
    session: &Session,
    budget: &mut usize,
    id: AttachmentId,
    cached_only: bool,
) -> Option<String> {
    session.check_attachment_distribution(id).ok()?;
    if let Some(cached) = session.cached_avatar(&id) {
        return cached;
    }
    if cached_only {
        return None;
    }
    if !session
        .client
        .attachment_info(id)
        .is_ok_and(|info| info.state.is_local())
    {
        return None;
    }
    session_avatar(session, budget, id)
}

#[cfg(test)]
mod staging_avatar_tests {
    use super::*;

    #[test]
    fn cold_avatar_is_not_read_in_cached_only_mode() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        crate::tests::unlock(&session, &fixture);
        let path = fixture.dir.path().join("cold-avatar.png");
        std::fs::write(&path, crate::media::tests::sample_png(2, 2)).unwrap();
        let attachment = session.prepare_attachment(&path).unwrap();
        let id = attachment.id.parse().unwrap();
        session.invalidate_cached_attachment(&id);
        session.client.test_make_downloaded_attachment(id).unwrap();
        let before = session.client.test_attachment_cache_state(id).unwrap();
        assert!(resolve_contact_avatar(&session, &mut 1, id, true).is_none());
        assert_eq!(
            session.client.test_attachment_cache_state(id).unwrap(),
            before
        );
        assert!(resolve_contact_avatar(&session, &mut 1, id, false).is_some());
    }
}

pub fn snapshot_contacts(
    session: &Session,
    addresses: &[(String, Option<String>)],
) -> SnapshotContacts {
    snapshot_contacts_projected(session, addresses, true, false)
}

pub(crate) fn snapshot_contacts_resolution_only(
    session: &Session,
    addresses: &[(String, Option<String>)],
    cached_only: bool,
) -> SnapshotContacts {
    snapshot_contacts_projected(session, addresses, false, cached_only)
}

fn snapshot_contacts_projected(
    session: &Session,
    addresses: &[(String, Option<String>)],
    include_books_and_sync: bool,
    cached_only: bool,
) -> SnapshotContacts {
    let (resolved, conflicts) = resolve_addresses_and_conflicts(&session.client, addresses);
    let mut budget = SNAPSHOT_AVATARS;
    let mut deferred_avatar = false;
    let resolution = resolved
        .into_iter()
        .map(|(address, contact)| {
            let mut view = json!({"displayName": contact.display_name});
            if let Some(id) = contact.contact_id {
                view["contactId"] = json!(id);
            }
            if let Some(id) = contact.book_id {
                view["bookId"] = json!(id);
            }
            if let Some(basis) = contact.basis {
                view["nameBasis"] = json!(basis);
            }
            if let Some(url) = contact.photo.and_then(|id| {
                if cached_only
                    && session.cached_avatar(&id).is_none()
                    && session.check_attachment_distribution(id).is_ok()
                    && session
                        .client
                        .attachment_info(id)
                        .is_ok_and(|info| info.state.is_local())
                {
                    deferred_avatar = true;
                }
                resolve_contact_avatar(session, &mut budget, id, cached_only)
            }) {
                view["photoDataUrl"] = json!(url);
            }
            (address, view)
        })
        .collect::<Map<_, _>>();
    let (books, pending_count, sync) = if include_books_and_sync {
        let books = list_books(session).ok();
        let pending_count = books.as_ref().map(|books| {
            books
                .iter()
                .filter_map(|book| book.get("pendingEditCount").and_then(Value::as_u64))
                .sum()
        });
        (books, pending_count, Some(sync_status(&session.client)))
    } else {
        (None, None, None)
    };
    SnapshotContacts {
        resolution: (!resolution.is_empty()).then_some(resolution),
        name_conflicts: (!conflicts.is_empty()).then_some(conflicts),
        books,
        pending_count,
        sync,
        deferred_avatar,
    }
}

/// Repair latch and newest authoritative projection, so the UI shows failure or staleness
/// instead of treating contacts as current.
pub fn sync_status(client: &Client) -> Value {
    use peppy_client_core::SnapshotProjectionState as State;
    let readiness = client
        .contact_sync_readiness_json()
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok());
    let projection = client
        .snapshot_projection_status()
        .ok()
        .flatten()
        .map(|status| {
            let state = match status.state {
                State::Draining | State::Staging => "rebuilding",
                State::Promoted => "current",
                State::Failed => "failed",
            };
            (state, status.reason)
        });
    shared::sync_status(
        client.contact_repair_required().unwrap_or(false),
        readiness,
        projection
            .as_ref()
            .map(|(state, reason)| (*state, reason.as_deref())),
    )
}

/// Manual repair: latches core's projection repair and wakes the live loop, which runs one
/// fenced compaction snapshot. Owned books are never republished wholesale.
pub fn request_repair(session: &Session) -> BridgeResult<Value> {
    session
        .client
        .request_contact_repair()
        .map_err(core_error)?;
    session
        .repair_attempted
        .store(false, std::sync::atomic::Ordering::SeqCst);
    session.repair_wake.notify_one();
    session.request_work();
    session.notify();
    Ok(sync_status(&session.client))
}

/// Phone numbers of contacts matching `query` (names or digits) as recipient candidates. The
/// recipient is the phone address (core-normalized E.164 when the number is valid for the
/// book's region; otherwise the raw digits, e.g. a short code), never a contact ID.
pub fn search_recipients(
    session: &Session,
    query: &str,
    source_device_id: Option<&str>,
) -> BridgeResult<Vec<Value>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    if query.chars().count() > 128 {
        return Err(invalid("The contact search is too long."));
    }
    let mut input =
        json!({"schema_version": 1, "query": query, "limit": shared::MAX_SEARCH_RESULTS});
    if let Some(source) = source_device_id.filter(|s| valid_id(s)) {
        input["source_device_id"] = json!(source);
    }
    let raw = parse_core(
        session
            .client
            .search_contact_recipients_json(&input.to_string()),
    )?;
    let mut budget = shared::MAX_SEARCH_RESULTS as usize;
    Ok(raw
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            shared::recipient_view(row, &mut |id| {
                resolve_contact_avatar(session, &mut budget, id, false)
            })
        })
        .collect())
}

/// Native banner title for a phone-number title (full previews only): the contact name when
/// the number resolves unambiguously, else the original title. Never used for hidden previews.
pub fn banner_title(client: &Client, title: &str, source_device_id: Option<&str>) -> String {
    resolve_addresses(
        client,
        &[(title.to_owned(), source_device_id.map(str::to_owned))],
    )
    .remove(title)
    .map_or_else(|| title.to_owned(), |contact| contact.display_name)
}

#[cfg(test)]
pub(crate) mod tests;
