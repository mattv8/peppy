//! Deliberately simulated carrier gateway support.  It uses the public client-core and HTTP
//! contracts; the only simulated side effect is an fsynced command-id journal.
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use futures_util::StreamExt;
use peppy_client_core::{
    AttachmentId, CipherObject, Client, CommandId, Cursor, DeviceId, MAX_REPLAY_PAGE,
    MAX_SNAPSHOT_MANIFEST_PAGE, MAX_SNAPSHOT_PAGE_BYTES, PermitDecision, RawReplayRecord,
    RawSnapshotRecord, SendResult, SnapshotManifestEntry, SnapshotProgress, SnapshotPurpose,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

mod transport;
pub mod worker_retention;
pub use transport::{HttpTransport, http_client, private_http_transport, public_http_transport};

#[derive(Debug, Error)]
pub enum SimulatorError {
    #[error("SIMULATED gateway HTTP request failed")]
    Http,
    #[error("SIMULATED gateway {0} request was rejected by the server")]
    Rejected(RejectedEndpoint),
    #[error("SIMULATED gateway received invalid response")]
    Response,
    #[error("SIMULATED gateway file operation failed")]
    Io,
    #[error("SIMULATED development TLS certificate is unreadable or invalid")]
    DevelopmentCertificate,
    #[error("client-core operation failed")]
    Core,
    #[error("SIMULATED identity has prior producer history; fresh pairing required")]
    FreshPairingRequired,
    #[error("SIMULATED attachment download could be retried without changing durable state")]
    RecoverableAttachmentDownload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectedEndpoint {
    Outbox,
    Media,
}

impl std::fmt::Display for RejectedEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Outbox => "outbox",
            Self::Media => "media",
        })
    }
}

/// Persisted protected simulator bearer and routing state. The database key is deliberately
/// separate and supplied through stdin or `PEPPY_SIMULATOR_DB_KEY_HEX` for developer tests.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SimulatorState {
    pub version: u8,
    #[serde(rename = "origin")]
    pub origin: String,
    #[serde(rename = "vaultId")]
    pub vault_id: String,
    #[serde(rename = "deviceId")]
    pub device_id: String,
    #[serde(rename = "deviceToken")]
    pub device_token: String,
}

pub const CREDENTIAL_FILE: &str = "credentials.json";
pub const DESKTOP_IMPORT_FILE: &str = "desktop-import.json";
pub const BOOTSTRAP_FILE: &str = "vault-bootstrap.json";
pub const DEVELOPER_KEY_FILE: &str = "SIMULATED-developer-db-key.hex";
pub const ROUTE_FILE: &str = "SIMULATED-route.json";
const MAX_JSON_RESPONSE_BYTES: usize = 8 * 1024 * 1024 + 64 * 1024;
const OUTBOX_BATCH: usize = 100;
const SNAPSHOT_APPLY_BATCH: usize = 1_000;

/// The result of one bounded durable replay request.
///
/// `replay_backlog` reflects the server page cursor, rather than the number of records that
/// happened to apply locally. Consumers can use it to schedule another bounded pass when a page
/// contains only duplicates, quarantined records, or records waiting for keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub applied: usize,
    pub replay_backlog: bool,
}

/// One bounded, eligible publication pass for a host worker.
///
/// `continuation` is true only when another already-sealed envelope is eligible after this pass;
/// it never asks a worker to spin on envelopes held by attachment dependencies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PendingPublicationReport {
    pub uploaded: usize,
    pub continuation: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimulatorRoute {
    pub subscription_id: String,
}

pub fn read_or_create_route(state_dir: &Path) -> Result<SimulatorRoute, SimulatorError> {
    let path = state_dir.join(ROUTE_FILE);
    if path.exists() {
        return serde_json::from_slice(&fs::read(path).map_err(|_| SimulatorError::Io)?)
            .map_err(|_| SimulatorError::Response);
    }
    let route = SimulatorRoute {
        subscription_id: "simulated-route-1".into(),
    };
    write_state_file(&path, &route)?;
    Ok(route)
}

/// Creates a new owner-only file and refuses to replace an existing path.
pub fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub fn write_state_file<T: Serialize>(path: &Path, value: &T) -> Result<(), SimulatorError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| SimulatorError::Response)?;
    let mut file = create_private_file(path).map_err(|_| SimulatorError::Io)?;
    file.write_all(&bytes).map_err(|_| SimulatorError::Io)?;
    file.sync_all().map_err(|_| SimulatorError::Io)
}

/// Returns the exact canonical origin accepted for authenticated simulator requests. HTTPS is
/// required except for explicit loopback development endpoints; paths, credentials, queries and
/// fragments are never accepted as part of an origin.
pub fn canonical_origin(value: &str) -> Result<String, SimulatorError> {
    let parsed = url::Url::parse(value).map_err(|_| SimulatorError::Response)?;
    if !transport::has_bare_origin_shape(&parsed) {
        return Err(SimulatorError::Response);
    }
    let loopback = transport::is_loopback_host(&parsed);
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
        return Err(SimulatorError::Response);
    }
    let canonical = parsed.origin().ascii_serialization();
    if canonical != value {
        return Err(SimulatorError::Response);
    }
    Ok(canonical)
}

pub fn read_state(path: &Path) -> Result<SimulatorState, SimulatorError> {
    let state: SimulatorState =
        serde_json::from_slice(&fs::read(path).map_err(|_| SimulatorError::Io)?)
            .map_err(|_| SimulatorError::Response)?;
    if state.version != 1 || state.device_token.is_empty() {
        return Err(SimulatorError::Response);
    }
    canonical_origin(&state.origin)?;
    Ok(state)
}

pub fn write_state(path: &Path, state: &SimulatorState) -> Result<(), SimulatorError> {
    canonical_origin(&state.origin)?;
    write_state_file(path, state)
}

fn decode_bounded_json(bytes: &[u8]) -> Result<serde_json::Value, SimulatorError> {
    if bytes.len() > MAX_JSON_RESPONSE_BYTES {
        return Err(SimulatorError::Response);
    }
    serde_json::from_slice(bytes).map_err(|_| SimulatorError::Response)
}

/// Reads one JSON response without allowing replay/snapshot metadata to exceed the server's 8 MiB
/// payload budget plus framing allowance.
pub async fn read_bounded_json(
    response: reqwest::Response,
) -> Result<serde_json::Value, SimulatorError> {
    let response = response
        .error_for_status()
        .map_err(|_| SimulatorError::Http)?;
    read_bounded_json_body(response).await
}

/// Collects a response body, failing as soon as it exceeds the bounded JSON payload budget.
pub(crate) async fn read_bounded_body(
    response: reqwest::Response,
) -> Result<Vec<u8>, SimulatorError> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| SimulatorError::Http)?;
        let next = bytes
            .len()
            .checked_add(chunk.len())
            .ok_or(SimulatorError::Response)?;
        if next > MAX_JSON_RESPONSE_BYTES {
            return Err(SimulatorError::Response);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_bounded_json_body(
    response: reqwest::Response,
) -> Result<serde_json::Value, SimulatorError> {
    decode_bounded_json(&read_bounded_body(response).await?)
}

fn is_producer_identity_conflict(status: reqwest::StatusCode, body: &serde_json::Value) -> bool {
    status == reqwest::StatusCode::CONFLICT && body["code"] == "idempotency_conflict"
}

fn snapshot_page_has_producer(records: &[serde_json::Value], device_id: DeviceId) -> bool {
    let own_device_id = device_id.0.to_string();
    records
        .iter()
        .any(|row| row["envelope"]["producer_device_id"].as_str() == Some(own_device_id.as_str()))
}

fn raw_replay_record(item: &serde_json::Value) -> Result<(Cursor, Vec<u8>), SimulatorError> {
    let cursor = Cursor(
        item["cursor"]
            .as_str()
            .ok_or(SimulatorError::Response)?
            .parse()
            .map_err(|_| SimulatorError::Response)?,
    );
    let envelope = item.get("envelope").ok_or(SimulatorError::Response)?;
    let raw = serde_json::to_vec(envelope).map_err(|_| SimulatorError::Response)?;
    Ok((cursor, raw))
}

/// HTTP durable replay. WebSocket notifications are intentionally only a hint; callers invoke
/// this after a hint or on their bounded periodic sync. Returns the number of records actually
/// applied by client-core, including across every bounded snapshot drain after a resync.
pub async fn sync_http(
    client: &Client,
    api_origin: &str,
    token: &str,
) -> Result<usize, SimulatorError> {
    Ok(sync_http_report(client, api_origin, token).await?.applied)
}

/// Replays one bounded durable page and exposes whether the fetched server page has more records.
pub async fn sync_http_report(
    client: &Client,
    api_origin: &str,
    token: &str,
) -> Result<SyncReport, SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    sync_http_with_transport_report(client, &transport, token).await
}

/// Syncs through a host-configured private transport whose origin and redirect policy were
/// validated when it was constructed.
pub async fn sync_http_with_transport(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
) -> Result<usize, SimulatorError> {
    Ok(sync_http_with_transport_report(client, transport, token)
        .await?
        .applied)
}

async fn blocking_core_result<T: Send + 'static>(
    client: &Client,
    f: impl FnOnce(Client) -> Result<T, peppy_client_core::Error> + Send + 'static,
) -> Result<Result<T, peppy_client_core::Error>, SimulatorError> {
    let client = client.clone();
    tokio::task::spawn_blocking(move || f(client))
        .await
        .map_err(|_| SimulatorError::Core)
}

async fn blocking_core<T: Send + 'static>(
    client: &Client,
    f: impl FnOnce(Client) -> Result<T, peppy_client_core::Error> + Send + 'static,
) -> Result<T, SimulatorError> {
    blocking_core_result(client, f)
        .await?
        .map_err(|_| SimulatorError::Core)
}

fn ingest_raw_records(
    client: &Client,
    records: &[RawReplayRecord],
) -> Result<(), peppy_client_core::Error> {
    let mut start = 0;
    while start < records.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < records.len() && end - start < MAX_REPLAY_PAGE {
            let next_bytes = bytes.saturating_add(records[end].envelope_json.len());
            if end > start && next_bytes > MAX_SNAPSHOT_PAGE_BYTES {
                break;
            }
            bytes = next_bytes;
            end += 1;
        }
        client.ingest_raw_batch(&records[start..end])?;
        start = end;
    }
    Ok(())
}

/// The private-transport counterpart to [`sync_http_report`].
pub async fn sync_http_with_transport_report(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
) -> Result<SyncReport, SimulatorError> {
    let api_origin = transport.origin();
    let http = transport.client();
    let after = blocking_core(client, |c| c.receive_cursor()).await?.0;
    let response = http
        .get(format!("{api_origin}/v1/events?after={after}&limit=100"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| SimulatorError::Http)?;
    if response.status() == reqwest::StatusCode::CONFLICT {
        return Ok(SyncReport {
            applied: resync_snapshot_with_transport(client, transport, token).await?,
            replay_backlog: false,
        });
    }
    let response = read_bounded_json(response).await?;
    let events = response["events"]
        .as_array()
        .ok_or(SimulatorError::Response)?;
    let records: Vec<RawReplayRecord> = events
        .iter()
        .map(|item| {
            let (cursor, envelope_json) = raw_replay_record(item)?;
            Ok(RawReplayRecord {
                cursor,
                envelope_json,
            })
        })
        .collect::<Result<_, SimulatorError>>()?;
    if !records.is_empty() {
        blocking_core(client, move |c| ingest_raw_records(&c, &records)).await?;
    }
    let replay_backlog = replay_backlog(&response)?;
    let applied = blocking_core(client, |c| c.apply_pending(100))
        .await?
        .applied;
    Ok(SyncReport {
        applied,
        replay_backlog,
    })
}

fn replay_backlog(page: &serde_json::Value) -> Result<bool, SimulatorError> {
    match page.get("next_after") {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(serde_json::Value::String(_)) => Ok(true),
        _ => Err(SimulatorError::Response),
    }
}

/// Declares that this simulator build fences every snapshot page. Older or unavailable servers
/// leave the declaration inactive so legacy sync can continue; rejected credentials still fail.
pub async fn declare_compaction_capability(
    api_origin: &str,
    token: &str,
) -> Result<bool, SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    declare_compaction_capability_with_transport(&transport, token).await
}

/// Declares compaction fencing through a host-configured private transport.
pub async fn declare_compaction_capability_with_transport(
    transport: &HttpTransport,
    token: &str,
) -> Result<bool, SimulatorError> {
    let response = match transport
        .client()
        .post(format!("{}/v1/compaction/capability", transport.origin()))
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return Ok(false),
    };
    match response.status() {
        reqwest::StatusCode::NO_CONTENT => Ok(true),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            Err(SimulatorError::Http)
        }
        _ => Ok(false),
    }
}

pub async fn publish_capabilities(
    api_origin: &str,
    token: &str,
    subscription_id: &str,
) -> Result<(), SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    publish_capabilities_with_transport(&transport, token, subscription_id).await
}

/// Publishes the simulator's SIM capabilities through a host-configured transport.
pub async fn publish_capabilities_with_transport(
    transport: &HttpTransport,
    token: &str,
    subscription_id: &str,
) -> Result<(), SimulatorError> {
    transport
        .client()
        .post(format!("{}/v1/capabilities", transport.origin()))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "simulator": true,
            "capabilities": {
                "sims": [{
                    "subscription_id": subscription_id,
                    "label": "Simulated SIM",
                    "sms": "available",
                    "mms": "available",
                    "mms_content_version": 3
                }]
            }
        }))
        .send()
        .await
        .map_err(|_| SimulatorError::Http)?
        .error_for_status()
        .map_err(|_| SimulatorError::Http)?;
    Ok(())
}

/// Imports immutable history in staged pages after a typed replay expiry/ahead response. Snapshot
/// commands remain historical inside client-core and therefore never reach carrier effects. The
/// return value is the accumulated `apply_pending` applied count, never the journaled count.
pub async fn resync_snapshot(
    client: &Client,
    api_origin: &str,
    token: &str,
) -> Result<usize, SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    resync_snapshot_with_transport(client, &transport, token).await
}

async fn resync_snapshot_with_transport(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
) -> Result<usize, SimulatorError> {
    import_snapshot(client, transport, token, None).await
}

/// Bootstraps a newly created simulator database from immutable history before any controls,
/// uploads, or permits are enabled. Prior records produced by this same device identity prove that
/// its original database was lost, so the identity must be freshly paired instead of reused.
pub async fn bootstrap_snapshot(
    client: &Client,
    api_origin: &str,
    token: &str,
    own_device_id: DeviceId,
) -> Result<usize, SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    import_snapshot(client, &transport, token, Some(own_device_id)).await
}

enum ManifestCutError {
    Fallback,
    Fatal(SimulatorError),
}

fn parse_manifest_cursor(value: &str) -> Option<Cursor> {
    if value.is_empty() || value.bytes().any(|byte| !byte.is_ascii_digit()) {
        return None;
    }
    value
        .parse::<u64>()
        .ok()
        .filter(|cursor| *cursor >= 1 && *cursor <= i64::MAX as u64 && cursor.to_string() == value)
        .map(Cursor)
}

fn lower_hex_digest(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut digest = [0_u8; 32];
    for (index, out) in digest.iter_mut().enumerate() {
        *out = (nibble(bytes[2 * index])? << 4) | nibble(bytes[2 * index + 1])?;
    }
    Some(digest)
}

fn parse_manifest_entries(entries: &[serde_json::Value]) -> Option<Vec<SnapshotManifestEntry>> {
    entries
        .iter()
        .map(|item| {
            let cursor = parse_manifest_cursor(item["cursor"].as_str()?)?;
            let digest = lower_hex_digest(item["digest"].as_str()?)?;
            let flags = u8::try_from(item["flags"].as_u64()?).ok()?;
            if flags > 0b11 {
                return None;
            }
            Some(SnapshotManifestEntry {
                cursor,
                digest,
                has_compaction: flags & 1 != 0,
                has_origin_tag: flags & 2 != 0,
            })
        })
        .collect()
}

fn parse_snapshot_records(
    records: &[serde_json::Value],
) -> Result<Vec<RawSnapshotRecord>, SimulatorError> {
    // Keep canonical raw JSON for C5: malformed/oversize records must be staged and
    // quarantined during drain, never discarded by host-side envelope parsing.
    records
        .iter()
        .map(|row| {
            Ok(RawSnapshotRecord {
                cursor: Cursor(
                    row["cursor"]
                        .as_str()
                        .ok_or(SimulatorError::Response)?
                        .parse()
                        .map_err(|_| SimulatorError::Response)?,
                ),
                envelope_json: serde_json::to_vec(&row["envelope"])
                    .map_err(|_| SimulatorError::Response)?,
            })
        })
        .collect()
}

async fn import_snapshot_manifest(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    high_water: Cursor,
    count: u64,
    compaction_generation: Option<u64>,
) -> Result<SnapshotProgress, ManifestCutError> {
    let api_origin = transport.origin();
    let http = transport.client();
    let mut progress = blocking_core(client, move |c| {
        c.begin_snapshot_with_manifest(high_water, count, compaction_generation)
    })
    .await
    .map_err(|_| ManifestCutError::Fallback)?;

    while progress.received_records < count {
        let compaction_param = progress
            .server_compaction_generation
            .map(|generation| format!("&compaction_generation={generation}"))
            .unwrap_or_default();
        let response = http
            .get(format!(
                "{api_origin}/v1/snapshot/manifest?high_water={}&after={}&limit={MAX_SNAPSHOT_MANIFEST_PAGE}{compaction_param}",
                high_water.0, progress.last_cursor.0,
            ))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| ManifestCutError::Fatal(SimulatorError::Http))?;
        if matches!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED
                | reqwest::StatusCode::FORBIDDEN
                | reqwest::StatusCode::CONFLICT
        ) {
            return Err(ManifestCutError::Fatal(SimulatorError::Http));
        }
        if !response.status().is_success() {
            return Err(ManifestCutError::Fallback);
        }
        let page = read_bounded_json_body(response)
            .await
            .map_err(|error| match error {
                SimulatorError::Http => ManifestCutError::Fatal(SimulatorError::Http),
                _ => ManifestCutError::Fallback,
            })?;
        let Some(entries) = page["entries"]
            .as_array()
            .filter(|entries| !entries.is_empty())
            .and_then(|entries| parse_manifest_entries(entries))
        else {
            return Err(ManifestCutError::Fallback);
        };
        let generation = progress.generation;
        let manifest = blocking_core(client, move |c| {
            c.append_snapshot_manifest(generation, &entries)
        })
        .await
        .map_err(|_| ManifestCutError::Fallback)?;
        progress = manifest.progress;
        let mut remaining = manifest.missing as usize;
        while remaining > 0 {
            let limit = remaining.min(200);
            let compaction_param = progress
                .server_compaction_generation
                .map(|generation| format!("&compaction_generation={generation}"))
                .unwrap_or_default();
            let page = read_bounded_json(
                http.get(format!(
                    "{api_origin}/v1/snapshot/records?high_water={}&after={}&limit={limit}{compaction_param}",
                    high_water.0, progress.last_cursor.0,
                ))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|_| ManifestCutError::Fatal(SimulatorError::Http))?,
            )
            .await
            .map_err(ManifestCutError::Fatal)?;
            let records = page["records"]
                .as_array()
                .ok_or(ManifestCutError::Fatal(SimulatorError::Response))?;
            if records.is_empty() {
                return Err(ManifestCutError::Fatal(SimulatorError::Response));
            }
            let parsed = parse_snapshot_records(records).map_err(ManifestCutError::Fatal)?;
            let batch_len = parsed.len();
            let generation = progress.generation;
            progress = blocking_core(client, move |c| {
                c.append_snapshot_raw_page(generation, &parsed)
            })
            .await
            .map_err(ManifestCutError::Fatal)?;
            remaining = remaining.saturating_sub(batch_len);
        }
    }
    Ok(progress)
}

async fn import_snapshot_records(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    high_water: Cursor,
    count: u64,
    compaction_generation: Option<u64>,
    reject_producer: Option<DeviceId>,
) -> Result<SnapshotProgress, SimulatorError> {
    let api_origin = transport.origin();
    let http = transport.client();
    let mut progress = blocking_core(client, move |c| {
        c.begin_snapshot_with_compaction(
            high_water,
            count,
            SnapshotPurpose::Resync,
            compaction_generation,
        )
    })
    .await?;
    let mut after = 0_u64;
    while progress.received_records < count {
        let page = read_bounded_json(
            http.get(format!(
                "{api_origin}/v1/snapshot/records?high_water={}&after={after}&limit=200{}",
                high_water.0,
                progress
                    .server_compaction_generation
                    .map(|generation| format!("&compaction_generation={generation}"))
                    .unwrap_or_default(),
            ))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| SimulatorError::Http)?,
        )
        .await?;
        let records = page["records"].as_array().ok_or(SimulatorError::Response)?;
        if records.is_empty() {
            return Err(SimulatorError::Response);
        }
        if reject_producer.is_some_and(|device_id| snapshot_page_has_producer(records, device_id)) {
            return Err(SimulatorError::FreshPairingRequired);
        }
        let parsed = parse_snapshot_records(records)?;
        after = parsed.last().ok_or(SimulatorError::Response)?.cursor.0;
        let generation = progress.generation;
        progress = blocking_core(client, move |c| {
            c.append_snapshot_raw_page(generation, &parsed)
        })
        .await?;
    }
    Ok(progress)
}

async fn import_snapshot(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    reject_producer: Option<DeviceId>,
) -> Result<usize, SimulatorError> {
    let api_origin = transport.origin();
    let http = transport.client();
    let snapshot = read_bounded_json(
        http.get(format!("{api_origin}/v1/snapshot"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| SimulatorError::Http)?,
    )
    .await?;
    let high_water = Cursor(
        snapshot["high_water_cursor"]
            .as_str()
            .ok_or(SimulatorError::Response)?
            .parse()
            .map_err(|_| SimulatorError::Response)?,
    );
    let count: u64 = snapshot["record_count"]
        .as_str()
        .ok_or(SimulatorError::Response)?
        .parse()
        .map_err(|_| SimulatorError::Response)?;
    let compaction_generation = match snapshot.get("compaction_supported") {
        None | Some(serde_json::Value::Bool(false)) => None,
        Some(serde_json::Value::Bool(true)) => {
            let value = snapshot["compaction_generation"]
                .as_str()
                .ok_or(SimulatorError::Response)?;
            let generation = value.parse::<u64>().map_err(|_| SimulatorError::Response)?;
            if generation.to_string() != value {
                return Err(SimulatorError::Response);
            }
            Some(generation)
        }
        _ => return Err(SimulatorError::Response),
    };
    let manifest_supported = match snapshot.get("manifest_supported") {
        None | Some(serde_json::Value::Bool(false)) => false,
        Some(serde_json::Value::Bool(true)) => true,
        _ => return Err(SimulatorError::Response),
    };
    // A 409 may arrive after a prior snapshot was published but before it fully drained. Core
    // deliberately rejects replacing that generation, so finish its bounded drain first.
    let applied = drain_published_snapshot(client).await?;
    let progress = if manifest_supported && reject_producer.is_none() {
        match import_snapshot_manifest(
            client,
            transport,
            token,
            high_water,
            count,
            compaction_generation,
        )
        .await
        {
            Ok(progress) => progress,
            Err(ManifestCutError::Fallback) => {
                import_snapshot_records(
                    client,
                    transport,
                    token,
                    high_water,
                    count,
                    compaction_generation,
                    reject_producer,
                )
                .await?
            }
            Err(ManifestCutError::Fatal(error)) => return Err(error),
        }
    } else {
        import_snapshot_records(
            client,
            transport,
            token,
            high_water,
            count,
            compaction_generation,
            reject_producer,
        )
        .await?
    };
    let generation = progress.generation;
    blocking_core(client, move |c| c.finish_snapshot(generation)).await?;
    applied
        .checked_add(drain_published_snapshot(client).await?)
        .ok_or(SimulatorError::Response)
}

async fn drain_published_snapshot(client: &Client) -> Result<usize, SimulatorError> {
    let mut applied = 0_usize;
    loop {
        let report = blocking_core(client, |c| c.apply_pending(SNAPSHOT_APPLY_BATCH)).await?;
        applied = applied
            .checked_add(report.applied)
            .ok_or(SimulatorError::Response)?;
        if report.snapshot_remaining == 0 {
            return Ok(applied);
        }
        tokio::task::yield_now().await;
    }
}

pub async fn upload_pending(
    client: &Client,
    api_origin: &str,
    token: &str,
) -> Result<usize, SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    upload_pending_with_transport(client, &transport, token).await
}

pub async fn upload_pending_with_transport(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
) -> Result<usize, SimulatorError> {
    upload_pending_with_transport_retention(client, transport, token, false).await
}

/// Publishes through a runtime that has completed retention negotiation.
pub async fn upload_pending_with_transport_retention(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
) -> Result<usize, SimulatorError> {
    let mut uploaded = 0_usize;
    loop {
        let pass = upload_pending_worker_batch_with_transport_retention(
            client,
            transport,
            token,
            retention_protocol,
        )
        .await?;
        uploaded = uploaded
            .checked_add(pass.uploaded)
            .ok_or(SimulatorError::Response)?;
        if pass.uploaded == 0 {
            return Ok(uploaded);
        }
    }
}

/// Publishes at most one host-worker batch. Public drain callers should use
/// `upload_pending_with_transport_retention`; workers schedule a later pass from `continuation`.
pub async fn upload_pending_worker_batch_with_transport_retention(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
) -> Result<PendingPublicationReport, SimulatorError> {
    let pending = blocking_core(client, |c| {
        c.seal_pending_batch(OUTBOX_BATCH)?;
        c.pending_outbox_batch(OUTBOX_BATCH)
    })
    .await?;
    if pending.is_empty() {
        return Ok(PendingPublicationReport::default());
    }
    let api_origin = transport.origin();
    let http = transport.client();
    for envelope in &pending {
        let response = retention_request(
            http.post(format!("{api_origin}/v1/events")),
            retention_protocol,
        )
        .bearer_auth(token)
        .json(envelope)
        .send()
        .await
        .map_err(|_| SimulatorError::Http)?;
        if response.status() == reqwest::StatusCode::CONFLICT {
            let body = read_bounded_json_body(response).await?;
            if is_producer_identity_conflict(reqwest::StatusCode::CONFLICT, &body) {
                return Err(SimulatorError::FreshPairingRequired);
            }
            if body
                .get("code")
                .and_then(serde_json::Value::as_str)
                .is_some()
            {
                return Err(SimulatorError::Rejected(RejectedEndpoint::Outbox));
            }
            return Err(SimulatorError::Http);
        }
        upload_response(response, RejectedEndpoint::Outbox).await?;
        let envelope_id = envelope.envelope_id;
        blocking_core(client, move |c| c.ack_outbox(envelope_id)).await?;
    }
    // Seal only one additional record for a later worker pass. This exposes a real eligible
    // continuation without scanning or spinning on envelopes held by media dependencies.
    let continuation = blocking_core(client, |c| {
        c.seal_pending_batch(1)?;
        Ok(!c.pending_outbox_batch(1)?.is_empty())
    })
    .await?;
    Ok(PendingPublicationReport {
        uploaded: pending.len(),
        continuation,
    })
}

/// Bounded native-host attachment transfer. File keys never leave client-core: this function sees
/// only ciphertext paths, authenticated sizes/digests, and opaque server object IDs.
pub async fn drain_media(
    client: &Client,
    api_origin: &str,
    token: &str,
    state_dir: &Path,
) -> Result<(), SimulatorError> {
    let transport = public_http_transport(api_origin)?;
    drain_media_with_transport(client, &transport, token, state_dir).await
}

pub async fn drain_media_with_transport(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    state_dir: &Path,
) -> Result<(), SimulatorError> {
    upload_media_with_transport(client, transport, token).await?;
    download_media_with_transport(client, transport, token, state_dir).await
}

/// Uploads pending attachment ciphertext without exposing media keys to the host.
pub async fn upload_media_with_transport(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
) -> Result<(), SimulatorError> {
    upload_media_with_transport_retention(client, transport, token, false).await
}

/// Uploads media with core-owned retention metadata after protocol negotiation.
pub async fn upload_media_with_transport_retention(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
) -> Result<(), SimulatorError> {
    let pending = blocking_core(client, |c| c.pending_uploads()).await?;
    for item in pending {
        upload_one_media_with_transport_retention(
            client,
            transport,
            token,
            retention_protocol,
            &item,
        )
        .await?;
    }
    Ok(())
}

/// Why one prepared attachment's upload did not succeed, decided from the server's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaUploadFailure {
    /// The vault quota or storage policy refuses the object for good: the connector publishes
    /// `QuotaFull`.
    Quota,
    /// The server refuses the object for good, for example because it is too large: `Failed`.
    Failed,
    /// Temporary. Retry later with the same attachment id; nothing is discarded.
    Retry,
    /// The server asked for fresh pairing; the pass must stop.
    FreshPairingRequired,
    /// A local client-core or file fault.
    Local,
}

/// One refused or failed step of a single-object upload, before classification.
enum UploadAttempt {
    /// A non-success status. `code` is the body's code when the server sent one.
    Refused {
        status: u16,
        code: Option<String>,
    },
    Failed(SimulatorError),
}

impl UploadAttempt {
    /// The bulk helper's historical error: a coded refusal is `Rejected(Media)`, anything else is
    /// `Http` or the local error.
    fn into_simulator(self) -> SimulatorError {
        match self {
            Self::Refused { code: Some(_), .. } => {
                SimulatorError::Rejected(RejectedEndpoint::Media)
            }
            Self::Refused { code: None, .. } => SimulatorError::Http,
            Self::Failed(error) => error,
        }
    }

    fn classify(self) -> MediaUploadFailure {
        match self {
            Self::Refused { status, code } => classify_refusal(status, code.as_deref()),
            Self::Failed(SimulatorError::Http | SimulatorError::Response) => {
                MediaUploadFailure::Retry
            }
            Self::Failed(SimulatorError::FreshPairingRequired) => {
                MediaUploadFailure::FreshPairingRequired
            }
            Self::Failed(_) => MediaUploadFailure::Local,
        }
    }
}

/// The server's refusal codes. Temporary responses retry with the same attachment; quota and
/// storage-policy refusals are terminal `QuotaFull`; an unknown code is a terminal failure.
fn classify_refusal(status: u16, code: Option<&str>) -> MediaUploadFailure {
    match (status, code) {
        // Timeouts and throttling are temporary by status, before any body code is read.
        (408 | 429, _) => MediaUploadFailure::Retry,
        (_, Some("vault_quota_exceeded" | "attachment_removed_by_storage_policy")) => {
            MediaUploadFailure::Quota
        }
        (
            409,
            Some(
                "storage_cleanup_pending"
                | "attachment_upload_in_progress"
                | "attachment_unavailable",
            ),
        )
        | (500..=599, _) => MediaUploadFailure::Retry,
        _ => MediaUploadFailure::Failed,
    }
}

/// Uploads one prepared attachment's ciphertext with its typed outcome. `item` comes from
/// `Client::pending_uploads`; no other attachment is touched. Retrying after any failure reuses
/// the same attachment id and finalizes a stored object instead of uploading it again.
pub async fn upload_one_media_outcome(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
    item: &CipherObject,
) -> Result<(), MediaUploadFailure> {
    upload_object(client, transport, token, retention_protocol, item, false)
        .await
        .map_err(UploadAttempt::classify)
}

/// Uploads one prepared attachment's ciphertext; the bulk helper's error contract.
pub async fn upload_one_media_with_transport_retention(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
    item: &CipherObject,
) -> Result<(), SimulatorError> {
    upload_object(client, transport, token, retention_protocol, item, false)
        .await
        .map_err(UploadAttempt::into_simulator)
}

/// Uploads one prepared object. The server keys the reservation by the attachment id this connector
/// prepared, so reconciliation starts from that id and not from a fresh reserve: a finalized
/// reservation stays finalizable after it expires, and finalize answers 200 for it. Only the
/// specific "not stored" answers fall through to reserve, PUT and finalize.
/// `crash_after_finalize` stops after the server finalized the object and before the local mark: a
/// simulated crash at that boundary. Only tests set it.
async fn upload_object(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
    item: &CipherObject,
    crash_after_finalize: bool,
) -> Result<(), UploadAttempt> {
    let known = item.attachment_id.to_string();
    match finalize(transport, token, retention_protocol, &known).await {
        Ok(()) => {}
        Err(error) if is_not_stored(&error) => {
            reserve_put_finalize(client, transport, token, retention_protocol, item).await?;
        }
        Err(error) => return Err(error),
    }
    if crash_after_finalize {
        return Err(UploadAttempt::Failed(SimulatorError::Core));
    }
    let attachment_id = item.attachment_id;
    blocking_core(client, move |c| {
        c.mark_attachment_uploaded(attachment_id, &known)
    })
    .await
    .map_err(UploadAttempt::Failed)
}

/// A finalize answer that means the server does not hold stored bytes for this id yet: the
/// reservation exists but is not uploaded (`attachment_unavailable`), or there is no live
/// reservation for it (`upload_reservation_not_found`).
fn is_not_stored(error: &UploadAttempt) -> bool {
    matches!(
        error,
        UploadAttempt::Refused { status: 409, code: Some(code) } if code == "attachment_unavailable"
    ) || matches!(
        error,
        UploadAttempt::Refused { status: 404, code: Some(code) } if code == "upload_reservation_not_found"
    )
}

async fn finalize(
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
    id: &str,
) -> Result<(), UploadAttempt> {
    let api_origin = transport.origin();
    let response = sent(
        retention_request(
            transport
                .client()
                .post(format!("{api_origin}/v1/attachments/{id}/finalize")),
            retention_protocol,
        )
        .bearer_auth(token)
        .send()
        .await,
    )?;
    checked(response).await.map(drop)
}

async fn reserve_put_finalize(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
    item: &CipherObject,
) -> Result<(), UploadAttempt> {
    let api_origin = transport.origin();
    let http = transport.client();
    let known = item.attachment_id.to_string();
    let attachment_id = item.attachment_id;
    let retention = blocking_core(client, move |c| {
        c.attachment_upload_retention(attachment_id)
    })
    .await
    .map_err(UploadAttempt::Failed)?;
    let retention_class = match retention.retention_class {
        peppy_client_core::AttachmentRetentionClass::Protected => "protected",
        peppy_client_core::AttachmentRetentionClass::MessageMedia => "message_media",
    };
    let reserved = sent(
        retention_request(
            http.post(format!("{api_origin}/v1/attachments/reserve")),
            retention_protocol,
        )
        .bearer_auth(token)
        .json(&serde_json::json!({"attachment_id":item.attachment_id.0,"declared_ciphertext_bytes":item.ciphertext_bytes,"declared_ciphertext_sha256":item.ciphertext_sha256,"retention_class":retention_class,"reference_tracking":retention.reference_tracking}))
        .send()
        .await,
    )?;
    match checked_json(reserved).await {
        Ok(_) => {}
        // The server still holds this reservation, finalized: reconcile it and never fail it.
        Err(UploadAttempt::Refused {
            status: 409,
            code: Some(code),
        }) if code == "attachment_reservation_conflict" => {
            return finalize(transport, token, retention_protocol, &known).await;
        }
        Err(error) => return Err(error),
    }
    let attachment_id = item.attachment_id;
    let path = blocking_core(client, move |c| c.native_cipher_file(attachment_id))
        .await
        .map_err(UploadAttempt::Failed)?;
    let source = tokio::fs::File::open(path)
        .await
        .map_err(|_| UploadAttempt::Failed(SimulatorError::Io))?;
    let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(source));
    let put = sent(
        retention_request(
            http.put(format!("{api_origin}/v1/attachments/{known}/upload")),
            retention_protocol,
        )
        .bearer_auth(token)
        .body(body)
        .send()
        .await,
    )?;
    checked(put).await?;
    finalize(transport, token, retention_protocol, &known).await
}

/// The single-item upload that stops after the server finalized the object and before the local
/// mark, as a crash at that boundary would. The connector arms it through its test seam.
#[cfg(any(test, feature = "test-support"))]
pub async fn upload_one_media_stopping_after_finalize(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    retention_protocol: bool,
    item: &CipherObject,
) -> Result<(), MediaUploadFailure> {
    upload_object(client, transport, token, retention_protocol, item, true)
        .await
        .map_err(UploadAttempt::classify)
}

fn sent(
    result: Result<reqwest::Response, reqwest::Error>,
) -> Result<reqwest::Response, UploadAttempt> {
    result.map_err(|_| UploadAttempt::Failed(SimulatorError::Http))
}

/// Passes a success through; turns any other status into a `Refused` carrying the body's code.
async fn checked(response: reqwest::Response) -> Result<reqwest::Response, UploadAttempt> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    Err(UploadAttempt::Refused {
        status: status.as_u16(),
        code: client_error_code(response).await,
    })
}

/// The JSON `code` of a client-error response. Other statuses, and client errors whose body is
/// unreadable or carries no string code, yield `None`.
async fn client_error_code(response: reqwest::Response) -> Option<String> {
    if !response.status().is_client_error() {
        return None;
    }
    read_bounded_json_body(response)
        .await
        .ok()
        .and_then(|body| {
            body.get("code")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
}

async fn checked_json(response: reqwest::Response) -> Result<serde_json::Value, UploadAttempt> {
    let response = checked(response).await?;
    read_bounded_json_body(response)
        .await
        .map_err(UploadAttempt::Failed)
}

fn retention_request(request: reqwest::RequestBuilder, enabled: bool) -> reqwest::RequestBuilder {
    if enabled {
        request.header(
            peppy_hosted_api::attachments::ATTACHMENT_RETENTION_PROTOCOL_HEADER,
            peppy_hosted_api::attachments::ATTACHMENT_RETENTION_PROTOCOL_VERSION,
        )
    } else {
        request
    }
}

/// Installs pending attachment ciphertext after removing stale simulator-only partial files.
pub async fn download_media_with_transport(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    state_dir: &Path,
) -> Result<(), SimulatorError> {
    download_media_with_transport_filtered(client, transport, token, state_dir, |_| true, |_, _| {})
        .await
}

/// Installs pending attachment ciphertext for items admitted by `should_attempt`, skipping
/// download directory setup and cleanup when no runnable downloads exist. Reports each attempted
/// attachment's outcome through `on_outcome` (`true` on install or storage-policy removal,
/// `false` on a recoverable download failure).
pub async fn download_media_with_transport_filtered(
    client: &Client,
    transport: &HttpTransport,
    token: &str,
    state_dir: &Path,
    mut should_attempt: impl FnMut(AttachmentId) -> bool,
    mut on_outcome: impl FnMut(AttachmentId, bool),
) -> Result<(), SimulatorError> {
    let runnable: Vec<_> = blocking_core(client, |c| c.pending_downloads())
        .await?
        .into_iter()
        .filter(|item| should_attempt(item.attachment_id))
        .collect();
    if runnable.is_empty() {
        return Ok(());
    }
    let api_origin = transport.origin();
    let http = transport.client();
    let download_dir = state_dir.join("SIMULATED-downloads");
    ensure_download_dir(state_dir, &download_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&download_dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| SimulatorError::Io)?;
    }
    remove_stale_download_parts(&download_dir).await?;
    let mut recoverable_failure = false;
    for item in runnable {
        let remote = item
            .remote_object_id
            .as_deref()
            .ok_or(SimulatorError::Response)?;
        remove_file_if_present(&download_dir.join(format!("{}.ppss", item.attachment_id.0)))
            .await?;
        let target = download_dir.join(format!(
            "{}.{}.part",
            item.attachment_id.0,
            uuid::Uuid::new_v4()
        ));
        let download = async {
            let mut output_options = tokio::fs::OpenOptions::new();
            output_options.write(true).create_new(true);
            #[cfg(unix)]
            {
                output_options.mode(0o600);
            }
            let mut output = output_options
                .open(&target)
                .await
                .map_err(|_| SimulatorError::Io)?;
            let response = http
                .get(format!("{api_origin}/v1/attachments/{remote}"))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|_| SimulatorError::RecoverableAttachmentDownload)?;
            if matches!(
                response.status(),
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
            ) {
                return Err(SimulatorError::Http);
            }
            if response.status() == reqwest::StatusCode::GONE {
                let body = read_bounded_json_body(response)
                    .await
                    .map_err(|_| SimulatorError::RecoverableAttachmentDownload)?;
                if body["code"] == "attachment_removed_by_storage_policy" {
                    let attachment_id = item.attachment_id;
                    blocking_core(client, move |c| {
                        c.report_attachment_removed_by_storage_policy(attachment_id)
                    })
                    .await?;
                    return Ok(());
                }
                return Err(SimulatorError::RecoverableAttachmentDownload);
            }
            let mut stream = response
                .error_for_status()
                .map_err(|_| SimulatorError::RecoverableAttachmentDownload)?
                .bytes_stream();
            let mut total = 0_u64;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| SimulatorError::RecoverableAttachmentDownload)?;
                total = total
                    .checked_add(chunk.len() as u64)
                    .ok_or(SimulatorError::RecoverableAttachmentDownload)?;
                if total > item.ciphertext_bytes {
                    return Err(SimulatorError::RecoverableAttachmentDownload);
                }
                tokio::io::AsyncWriteExt::write_all(&mut output, &chunk)
                    .await
                    .map_err(|_| SimulatorError::Io)?;
            }
            tokio::io::AsyncWriteExt::flush(&mut output)
                .await
                .map_err(|_| SimulatorError::Io)?;
            let attachment_id = item.attachment_id;
            let install_target = target.clone();
            match blocking_core_result(client, move |c| {
                c.install_downloaded_attachment(attachment_id, &install_target)
            })
            .await?
            {
                Ok(()) => Ok(()),
                Err(peppy_client_core::Error::InvalidMedia) => {
                    Err(SimulatorError::RecoverableAttachmentDownload)
                }
                Err(_) => Err(SimulatorError::Core),
            }
        }
        .await;
        let _ = tokio::fs::remove_file(&target).await;
        match download {
            Ok(()) => on_outcome(item.attachment_id, true),
            Err(SimulatorError::RecoverableAttachmentDownload) => {
                on_outcome(item.attachment_id, false);
                recoverable_failure = true;
            }
            result => result?,
        }
    }
    if recoverable_failure {
        Err(SimulatorError::RecoverableAttachmentDownload)
    } else {
        Ok(())
    }
}

async fn upload_response(
    response: reqwest::Response,
    endpoint: RejectedEndpoint,
) -> Result<reqwest::Response, SimulatorError> {
    if response.status().is_success() {
        return Ok(response);
    }
    match client_error_code(response).await {
        Some(_) => Err(SimulatorError::Rejected(endpoint)),
        None => Err(SimulatorError::Http),
    }
}

async fn remove_stale_download_parts(download_dir: &Path) -> Result<(), SimulatorError> {
    let mut entries = tokio::fs::read_dir(download_dir)
        .await
        .map_err(|_| SimulatorError::Io)?;
    while let Some(entry) = entries.next_entry().await.map_err(|_| SimulatorError::Io)? {
        if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "part")
        {
            remove_file_if_present(&entry.path()).await?;
        }
    }
    Ok(())
}

fn ensure_download_dir(state_dir: &Path, download_dir: &Path) -> Result<(), SimulatorError> {
    fs::create_dir_all(state_dir).map_err(|_| SimulatorError::Io)?;
    match fs::symlink_metadata(download_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() => {
            Err(SimulatorError::Io)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(download_dir).map_err(|_| SimulatorError::Io)
        }
        Err(_) => Err(SimulatorError::Io),
    }
}

async fn remove_file_if_present(path: &Path) -> Result<(), SimulatorError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(SimulatorError::Io),
    }
}

fn open_private_effect_log(path: &Path) -> Result<std::fs::File, SimulatorError> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|_| SimulatorError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|_| SimulatorError::Io)?;
    }
    Ok(file)
}

/// Execute one simulated carrier attempt. The effect journal is fsynced *after* client-core's
/// durable permit. `crash_after_effect` models process death before the encrypted result exists.
pub fn run_one_carrier_effect(
    client: &Client,
    effects: &Path,
    crash_after_effect: bool,
) -> Result<bool, SimulatorError> {
    let Some(command) = client
        .pending_commands()
        .map_err(|_| SimulatorError::Core)?
        .into_iter()
        .next()
    else {
        return Ok(false);
    };
    run_selected_carrier_effect(client, effects, command.command_id, crash_after_effect)
}

/// Runtime route fence: commands for another advertised SIM remain durable reconciliation work,
/// not simulated carrier effects.
pub fn run_one_carrier_effect_for_route(
    client: &Client,
    effects: &Path,
    subscription_id: &str,
    crash_after_effect: bool,
) -> Result<bool, SimulatorError> {
    let command = client
        .pending_commands()
        .map_err(|_| SimulatorError::Core)?
        .into_iter()
        .find(|command| command.subscription_id == subscription_id);
    let Some(command) = command else {
        return Ok(false);
    };
    run_selected_carrier_effect(client, effects, command.command_id, crash_after_effect)
}

fn run_selected_carrier_effect(
    client: &Client,
    effects: &Path,
    command_id: CommandId,
    crash_after_effect: bool,
) -> Result<bool, SimulatorError> {
    let permit = client
        .begin_send_attempt(command_id)
        .map_err(|_| SimulatorError::Core)?;
    let PermitDecision::Permit(_) = permit else {
        return Ok(false);
    };
    let mut effect = open_private_effect_log(effects)?;
    writeln!(effect, "{}", command_id.0).map_err(|_| SimulatorError::Io)?;
    effect.sync_all().map_err(|_| SimulatorError::Io)?;
    if crash_after_effect {
        return Ok(true);
    }
    client
        .record_send_result(command_id, SendResult::Sent)
        .map_err(|_| SimulatorError::Core)?;
    Ok(true)
}

pub fn effects_path(state_dir: &Path) -> PathBuf {
    state_dir.join("SIMULATED-carrier-effects.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_origins_are_canonical_https_or_loopback() {
        assert_eq!(
            canonical_origin("https://push.example.test").unwrap(),
            "https://push.example.test"
        );
        assert_eq!(
            canonical_origin("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            canonical_origin("http://[::1]:8080").unwrap(),
            "http://[::1]:8080"
        );
        for rejected in [
            "http://push.example.test",
            "https://push.example.test/",
            "https://user@push.example.test",
            "https://push.example.test/path",
            "https://push.example.test?query=1",
            "file:///tmp/socket",
        ] {
            assert!(
                matches!(canonical_origin(rejected), Err(SimulatorError::Response)),
                "accepted {rejected}"
            );
        }
    }

    #[test]
    fn json_and_raw_replay_boundaries_fail_closed_without_typed_envelope_parsing() {
        assert!(decode_bounded_json(br#"{"ok":true}"#).is_ok());
        assert!(matches!(
            decode_bounded_json(&vec![b' '; MAX_JSON_RESPONSE_BYTES + 1]),
            Err(SimulatorError::Response)
        ));
        let malformed = serde_json::json!({"cursor":"7","envelope":{"not":"an envelope"}});
        let (cursor, raw) = raw_replay_record(&malformed).unwrap();
        assert_eq!(cursor, Cursor(7));
        assert!(serde_json::from_slice::<peppy_client_core::Envelope>(&raw).is_err());
    }

    #[test]
    fn replay_backlog_uses_the_fetched_page_cursor_not_local_apply_count() {
        assert!(replay_backlog(&serde_json::json!({"next_after":"100"})).unwrap());
        assert!(!replay_backlog(&serde_json::json!({"next_after":null})).unwrap());
        assert!(matches!(
            replay_backlog(&serde_json::json!({"next_after":100})),
            Err(SimulatorError::Response)
        ));
    }

    #[tokio::test]
    async fn published_snapshot_drains_before_a_replacement_snapshot_begins() {
        let temp = tempfile::TempDir::new().unwrap();
        let vault = fake_http_tests::vault();
        let client = fake_http_tests::client(temp.path(), "client", &vault, DeviceId::new());
        let published = client
            .begin_snapshot(Cursor(1), 1, SnapshotPurpose::Resync)
            .unwrap();
        client
            .append_snapshot_raw_page(
                published.generation,
                &[RawSnapshotRecord {
                    cursor: Cursor(1),
                    envelope_json: br#"{"not":"an envelope"}"#.to_vec(),
                }],
            )
            .unwrap();
        client.finish_snapshot(published.generation).unwrap();

        assert_eq!(drain_published_snapshot(&client).await.unwrap(), 0);
        assert!(
            client
                .begin_snapshot(Cursor(1), 0, SnapshotPurpose::Resync)
                .is_ok()
        );
    }

    #[test]
    fn producer_idempotency_conflict_requires_fresh_pairing() {
        assert!(is_producer_identity_conflict(
            reqwest::StatusCode::CONFLICT,
            &serde_json::json!({"code":"idempotency_conflict"})
        ));
        assert!(!is_producer_identity_conflict(
            reqwest::StatusCode::CONFLICT,
            &serde_json::json!({"code":"retired_key_epoch"})
        ));
    }

    #[test]
    fn snapshot_identity_comparison_detects_only_own_producer_history() {
        let own = DeviceId::new();
        let other = DeviceId::new();
        let records = vec![serde_json::json!({
            "envelope":{"producer_device_id":own.0}
        })];
        assert!(snapshot_page_has_producer(&records, own));
        assert!(!snapshot_page_has_producer(&records, other));
    }

    #[cfg(unix)]
    #[test]
    fn credential_state_is_private_at_creation() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("credentials.json");
        write_state(
            &path,
            &SimulatorState {
                version: 1,
                origin: "https://push.example.test".into(),
                vault_id: "vault".into(),
                device_id: "device".into(),
                device_token: "not-logged".into(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(test)]
mod fake_http_tests {
    use std::{
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path as AxumPath, State},
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::{get, post, put},
    };
    use peppy_client_core::{
        AttachmentState, ClientConfig, ConversationId, DatabaseKey, GatewayRoute, IncomingMms,
        KeyProfile, OutgoingSms, VaultCheckHeader, VaultId,
    };
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use tempfile::TempDir;

    use super::*;

    const PHRASE: &str = "correct horse battery staple";

    /// Download behaviour served for each successive GET of the stored ciphertext.
    #[derive(Clone, Copy)]
    enum Download {
        ServerError,
        Truncated,
        Complete,
        StoragePolicyRemoved,
        GenericGone,
        EmptyGone,
        MalformedGone,
    }

    #[derive(Default)]
    struct FakeState {
        ciphertext: Vec<u8>,
        events: Vec<serde_json::Value>,
        downloads: Vec<Download>,
        reject_events: bool,
        event_status: Option<StatusCode>,
        reject_media: bool,
        /// Refusals answered, in order, before the next PUT succeeds. `None` answers with an empty
        /// body, as a proxy does.
        upload_refusals: Vec<(StatusCode, Option<&'static str>)>,
        /// Refusals answered, in order, by finalize once the object is uploaded.
        finalize_refusals: Vec<(StatusCode, Option<&'static str>)>,
        /// Object ids whose bytes were stored, as the server tracks them per reservation.
        uploaded: std::collections::HashSet<String>,
        puts: usize,
    }

    type Shared = Arc<Mutex<FakeState>>;

    /// The remote id is the reserved id, so each object has its own upload state.
    async fn reserve(State(state): State<Shared>, Json(body): Json<serde_json::Value>) -> Response {
        if state.lock().unwrap().reject_media {
            return policy_rejection();
        }
        Json(serde_json::json!({ "attachment_id": body["attachment_id"] })).into_response()
    }

    async fn upload(
        State(state): State<Shared>,
        AxumPath(id): AxumPath<String>,
        body: Bytes,
    ) -> Response {
        let mut state = state.lock().unwrap();
        state.puts += 1;
        if !state.upload_refusals.is_empty() {
            let (status, code) = state.upload_refusals.remove(0);
            return refusal(status, code);
        }
        state.ciphertext = body.to_vec();
        state.uploaded.insert(id);
        StatusCode::NO_CONTENT.into_response()
    }

    fn refusal(status: StatusCode, code: Option<&'static str>) -> Response {
        match code {
            Some(code) => (status, Json(serde_json::json!({ "code": code }))).into_response(),
            None => status.into_response(),
        }
    }

    /// Like the server: finalize of an object that was never uploaded is `attachment_unavailable`.
    async fn finalize(State(state): State<Shared>, AxumPath(id): AxumPath<String>) -> Response {
        let mut state = state.lock().unwrap();
        if !state.uploaded.contains(&id) {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "code": "attachment_unavailable" })),
            )
                .into_response();
        }
        if !state.finalize_refusals.is_empty() {
            let (status, code) = state.finalize_refusals.remove(0);
            return refusal(status, code);
        }
        Json(serde_json::json!({ "attachment_id": id, "duplicate": false })).into_response()
    }

    async fn event(
        State(state): State<Shared>,
        Json(envelope): Json<serde_json::Value>,
    ) -> Response {
        let mut state = state.lock().unwrap();
        if let Some(status) = state.event_status {
            return status.into_response();
        }
        if state.reject_events {
            return policy_rejection();
        }
        state.events.push(envelope);
        Json(serde_json::json!({ "cursor": state.events.len().to_string(), "duplicate": false }))
            .into_response()
    }

    fn policy_rejection() -> Response {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"code":"operation_not_permitted"})),
        )
            .into_response()
    }

    async fn download(State(state): State<Shared>) -> Response {
        let mut state = state.lock().unwrap();
        let mode = if state.downloads.is_empty() {
            Download::Complete
        } else {
            state.downloads.remove(0)
        };
        match mode {
            Download::ServerError => {
                (StatusCode::INTERNAL_SERVER_ERROR, Vec::new()).into_response()
            }
            Download::Truncated => (
                StatusCode::OK,
                state.ciphertext[..state.ciphertext.len() - 1].to_vec(),
            )
                .into_response(),
            Download::Complete => (StatusCode::OK, state.ciphertext.clone()).into_response(),
            Download::StoragePolicyRemoved => (
                StatusCode::GONE,
                Json(serde_json::json!({"code":"attachment_removed_by_storage_policy"})),
            )
                .into_response(),
            Download::GenericGone => (
                StatusCode::GONE,
                Json(serde_json::json!({"code":"not_found"})),
            )
                .into_response(),
            Download::EmptyGone => (StatusCode::GONE, Vec::new()).into_response(),
            Download::MalformedGone => (StatusCode::GONE, b"not json".to_vec()).into_response(),
        }
    }

    async fn start_fake(state: Shared) -> String {
        let router = Router::new()
            .route("/v1/attachments/reserve", post(reserve))
            .route("/v1/attachments/{id}/upload", put(upload))
            .route("/v1/attachments/{id}/finalize", post(finalize))
            .route("/v1/attachments/{id}", get(download))
            .route("/v1/events", post(event))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    pub(super) struct Vault {
        id: VaultId,
        profile: KeyProfile,
        header: VaultCheckHeader,
    }

    pub(super) fn vault() -> Vault {
        let id = VaultId::new();
        let profile = KeyProfile::new(id.0, 1).unwrap();
        let root = derive_root_key(PHRASE, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        Vault {
            id,
            profile,
            header,
        }
    }

    pub(super) fn client(dir: &Path, name: &str, vault: &Vault, device_id: DeviceId) -> Client {
        let client = Client::open(
            ClientConfig {
                database_path: dir.join(format!("{name}.db")),
                vault_id: vault.id,
                device_id,
            },
            DatabaseKey::new(&[name.as_bytes()[0]; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&vault.profile, &vault.header, PHRASE)
            .unwrap();
        client
    }

    /// Delivers every captured event to `client` in server cursor order.
    fn deliver(client: &Client, state: &Shared, first_cursor: usize) {
        let events = state.lock().unwrap().events.clone();
        for (index, envelope) in events.iter().enumerate().skip(first_cursor - 1) {
            client
                .ingest_raw(
                    &serde_json::to_vec(envelope).unwrap(),
                    Cursor(index as u64 + 1),
                )
                .unwrap();
        }
        client.apply_pending(100).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupted_downloads_leave_no_partial_file_and_retry_installs() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
        let png = fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/media/valid-1x1.png"),
        )
        .unwrap();
        let source = temp.path().join("incoming.png");
        fs::write(&source, &png).unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "SIMULATED image".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fake-mms-1".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        let gateway_dir = temp.path().join("gateway-state");
        drain_media(&gateway, &origin, "token", &gateway_dir)
            .await
            .unwrap();
        assert_eq!(upload_pending(&gateway, &origin, "token").await.unwrap(), 2);
        deliver(&desktop, &state, 1);
        let pending = desktop.pending_downloads().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].remote_object_id.is_some());

        let desktop_dir = temp.path().join("desktop-state");
        let download_dir = desktop_dir.join("SIMULATED-downloads");
        fs::create_dir_all(&download_dir).unwrap();
        let stale_partial = download_dir.join("interrupted.part");
        let legacy_partial = download_dir.join(format!("{}.ppss", attachment.attachment_id.0));
        fs::write(&stale_partial, b"partial").unwrap();
        fs::write(&legacy_partial, b"legacy").unwrap();
        state.lock().unwrap().downloads = vec![Download::ServerError, Download::Truncated];
        assert!(matches!(
            drain_media(&desktop, &origin, "token", &desktop_dir).await,
            Err(SimulatorError::RecoverableAttachmentDownload)
        ));
        assert!(!stale_partial.exists(), "stale partial was not removed");
        assert!(!legacy_partial.exists(), "legacy partial was not removed");
        assert!(matches!(
            drain_media(&desktop, &origin, "token", &desktop_dir).await,
            Err(SimulatorError::RecoverableAttachmentDownload)
        ));
        assert!(
            fs::read_dir(&download_dir).unwrap().all(|entry| entry
                .unwrap()
                .path()
                .extension()
                .is_none_or(|extension| extension != "part")),
            "install failure left a partial download"
        );
        assert_eq!(
            desktop
                .attachment_info(attachment.attachment_id)
                .unwrap()
                .state,
            AttachmentState::PendingDownload
        );

        drain_media(&desktop, &origin, "token", &desktop_dir)
            .await
            .unwrap();
        assert!(fs::read_dir(&download_dir).unwrap().all(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_none_or(|extension| extension != "part")
        }));
        assert!(desktop.pending_downloads().unwrap().is_empty());
        let plaintext = desktop
            .open_native_plaintext(attachment.attachment_id)
            .unwrap();
        assert_eq!(fs::read(plaintext.path()).unwrap(), png);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unavailable_attachment_does_not_block_later_download() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
        let source = temp.path().join("incoming.png");
        fs::write(&source, b"image data").unwrap();
        for index in 0..2 {
            let attachment = gateway
                .prepare_attachment(&source, "image/png", "incoming.png")
                .unwrap();
            gateway
                .capture_incoming_mms(IncomingMms {
                    conversation_id: None,
                    sender_address: "+15555550100".into(),
                    body: "image".into(),
                    recipients: Vec::new(),
                    subject: None,
                    provider_message_id: Some(format!("image-{index}")),
                    imported: false,
                    attachment_ids: vec![attachment.attachment_id],
                })
                .unwrap();
        }
        drain_media(
            &gateway,
            &origin,
            "token",
            &temp.path().join("gateway-state"),
        )
        .await
        .unwrap();
        upload_pending(&gateway, &origin, "token").await.unwrap();
        deliver(&desktop, &state, 1);
        let pending = desktop.pending_downloads().unwrap();
        assert_eq!(pending.len(), 2);
        state.lock().unwrap().downloads = vec![Download::GenericGone, Download::Complete];
        assert!(matches!(
            drain_media(
                &desktop,
                &origin,
                "token",
                &temp.path().join("desktop-state")
            )
            .await,
            Err(SimulatorError::RecoverableAttachmentDownload)
        ));
        let remaining = desktop.pending_downloads().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].attachment_id, pending[0].attachment_id);
        assert!(
            desktop
                .open_native_plaintext(pending[1].attachment_id)
                .is_ok()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn typed_storage_policy_removal_is_recorded_and_generic_gone_still_fails() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
        let source = temp.path().join("incoming.png");
        fs::write(&source, b"ciphertext input").unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "SIMULATED image".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("storage-policy-removal".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        drain_media(
            &gateway,
            &origin,
            "token",
            &temp.path().join("gateway-state"),
        )
        .await
        .unwrap();
        upload_pending(&gateway, &origin, "token").await.unwrap();
        deliver(&desktop, &state, 1);

        for failure in [
            Download::GenericGone,
            Download::EmptyGone,
            Download::MalformedGone,
        ] {
            state.lock().unwrap().downloads = vec![failure];
            assert!(matches!(
                download_media_with_transport(
                    &desktop,
                    &private_http_transport(&origin).unwrap(),
                    "token",
                    &temp.path().join("desktop-state"),
                )
                .await,
                Err(SimulatorError::RecoverableAttachmentDownload)
            ));
            assert_eq!(desktop.pending_downloads().unwrap().len(), 1);
        }

        state.lock().unwrap().downloads = vec![Download::StoragePolicyRemoved];
        download_media_with_transport(
            &desktop,
            &private_http_transport(&origin).unwrap(),
            "token",
            &temp.path().join("desktop-state"),
        )
        .await
        .unwrap();
        assert!(desktop.pending_downloads().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redirect_outbox_response_is_not_acknowledged() {
        let state: Shared = Arc::default();
        state.lock().unwrap().event_status = Some(StatusCode::FOUND);
        let origin = start_fake(state).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let client = client(temp.path(), "client", &vault, DeviceId::new());
        client
            .queue_send(
                OutgoingSms {
                    conversation_id: ConversationId::new(),
                    recipients: vec!["+15555550100".into()],
                    body: "SIMULATED redirect".into(),
                },
                GatewayRoute::Carrier {
                    gateway_device_id: DeviceId::new(),
                    subscription_id: "simulated-route-1".into(),
                },
            )
            .unwrap();

        assert!(matches!(
            upload_pending(&client, &origin, "token").await,
            Err(SimulatorError::Http)
        ));
        assert_eq!(client.pending_outbox_batch(OUTBOX_BATCH).unwrap().len(), 2);
    }

    /// One prepared attachment on a fake server, ready for a single-item upload.
    async fn one_prepared_attachment(
        state: &Shared,
    ) -> (TempDir, Client, HttpTransport, CipherObject) {
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let png = fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/media/valid-1x1.png"),
        )
        .unwrap();
        let source = temp.path().join("incoming.png");
        fs::write(&source, &png).unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "one image".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fake-mms-3".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        let object = gateway.pending_uploads().unwrap().remove(0);
        let transport = private_http_transport(&origin).unwrap();
        (temp, gateway, transport, object)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retryable_upload_refusals_keep_the_attachment_and_succeed_on_the_next_attempt() {
        for (status, code) in [
            (409, "storage_cleanup_pending"),
            (429, "too_many_uploads"),
            (408, "upload_timeout"),
        ] {
            let state: Shared = Arc::new(Mutex::new(FakeState {
                upload_refusals: vec![(StatusCode::from_u16(status).unwrap(), Some(code))],
                ..FakeState::default()
            }));
            let (_temp, gateway, transport, object) = one_prepared_attachment(&state).await;

            assert_eq!(
                upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
                Err(MediaUploadFailure::Retry),
                "{code} is temporary"
            );
            assert_eq!(
                gateway.pending_uploads().unwrap().len(),
                1,
                "{code}: still pending"
            );

            assert_eq!(
                upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
                Ok(()),
                "{code} then succeeds"
            );
            assert!(
                gateway.pending_uploads().unwrap().is_empty(),
                "{code}: uploaded"
            );
            assert!(
                !state.lock().unwrap().ciphertext.is_empty(),
                "{code}: bytes stored"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn terminal_and_unknown_refusals_are_classified_without_retry() {
        let cases = [
            (413, "vault_quota_exceeded", MediaUploadFailure::Quota),
            (413, "attachment_too_large", MediaUploadFailure::Failed),
            (422, "ciphertext_mismatch", MediaUploadFailure::Failed),
            (400, "invented_code", MediaUploadFailure::Failed),
            (503, "storage_unavailable", MediaUploadFailure::Retry),
        ];
        for (status, code, expected) in cases {
            let state: Shared = Arc::new(Mutex::new(FakeState {
                upload_refusals: vec![(StatusCode::from_u16(status).unwrap(), Some(code))],
                ..FakeState::default()
            }));
            let (_temp, gateway, transport, object) = one_prepared_attachment(&state).await;
            assert_eq!(
                upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
                Err(expected),
                "{status} {code}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_interrupted_finalize_is_reconciled_without_a_second_put() {
        let state: Shared = Arc::new(Mutex::new(FakeState {
            finalize_refusals: vec![(StatusCode::SERVICE_UNAVAILABLE, Some("storage_unavailable"))],
            ..FakeState::default()
        }));
        let (_temp, gateway, transport, object) = one_prepared_attachment(&state).await;

        assert_eq!(
            upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
            Err(MediaUploadFailure::Retry)
        );
        assert_eq!(state.lock().unwrap().puts, 1);

        assert_eq!(
            upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
            Ok(())
        );
        assert_eq!(
            state.lock().unwrap().puts,
            1,
            "the retry finalizes the stored object instead of PUTting it again"
        );
        assert!(gateway.pending_uploads().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timeout_and_throttling_status_wins_over_a_body_code() {
        // A 429 or 408 is temporary by status, even with a body code that reads as quota.
        for (status, code) in [
            (429, "vault_quota_exceeded"),
            (408, "attachment_removed_by_storage_policy"),
        ] {
            let state: Shared = Arc::new(Mutex::new(FakeState {
                upload_refusals: vec![(StatusCode::from_u16(status).unwrap(), Some(code))],
                ..FakeState::default()
            }));
            let (_temp, gateway, transport, object) = one_prepared_attachment(&state).await;
            assert_eq!(
                upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
                Err(MediaUploadFailure::Retry),
                "{status} {code}"
            );
            assert_eq!(
                gateway.pending_uploads().unwrap().len(),
                1,
                "{status} {code}: kept"
            );
        }
    }

    /// Arms one refusal on the fake before an upload.
    type ArmRefusal = fn(&mut FakeState, StatusCode);

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uncoded_proxy_timeouts_and_throttling_retry_by_status() {
        let cases: [(&str, ArmRefusal); 3] = [
            ("PUT 408", |state, status| {
                state.upload_refusals = vec![(status, None)];
            }),
            ("PUT 429", |state, status| {
                state.upload_refusals = vec![(status, None)];
            }),
            ("finalize 429", |state, status| {
                state.finalize_refusals = vec![(status, None)];
            }),
        ];
        for (label, arm) in cases {
            let status = if label.ends_with("408") {
                StatusCode::REQUEST_TIMEOUT
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            let mut fake = FakeState::default();
            arm(&mut fake, status);
            let state: Shared = Arc::new(Mutex::new(fake));
            let (_temp, gateway, transport, object) = one_prepared_attachment(&state).await;

            assert_eq!(
                upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
                Err(MediaUploadFailure::Retry),
                "{label}: an uncoded {status} is temporary"
            );
            assert_eq!(
                gateway.pending_uploads().unwrap().len(),
                1,
                "{label}: still pending"
            );
            assert_eq!(
                upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
                Ok(()),
                "{label}: the same id succeeds next"
            );
            assert!(gateway.pending_uploads().unwrap().is_empty(), "{label}");
        }
    }

    /// The single-item upload, stopped after the server finalized the object and before the local mark.
    async fn upload_crashing_after_finalize(
        client: &Client,
        transport: &HttpTransport,
        item: &CipherObject,
    ) -> Result<(), UploadAttempt> {
        upload_object(client, transport, "token", false, item, true).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_crash_after_finalize_before_the_mark_retries_without_a_second_put() {
        let state: Shared = Arc::new(Mutex::new(FakeState::default()));
        let (_temp, gateway, transport, object) = one_prepared_attachment(&state).await;

        assert!(
            upload_crashing_after_finalize(&gateway, &transport, &object)
                .await
                .is_err()
        );
        assert_eq!(state.lock().unwrap().puts, 1);
        assert_eq!(
            gateway.pending_uploads().unwrap().len(),
            1,
            "not marked locally"
        );

        assert_eq!(
            upload_one_media_outcome(&gateway, &transport, "token", false, &object).await,
            Ok(())
        );
        assert_eq!(
            state.lock().unwrap().puts,
            1,
            "the retry finalizes, it does not PUT"
        );
        assert!(gateway.pending_uploads().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_media_item_uploads_without_touching_the_others() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let png = fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/media/valid-1x1.png"),
        )
        .unwrap();
        let mut attachment_ids = Vec::new();
        for name in ["first.png", "second.png"] {
            let source = temp.path().join(name);
            fs::write(&source, &png).unwrap();
            attachment_ids.push(
                gateway
                    .prepare_attachment(&source, "image/png", name)
                    .unwrap()
                    .attachment_id,
            );
        }
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "two images".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fake-mms-2".into()),
                imported: false,
                attachment_ids: attachment_ids.clone(),
            })
            .unwrap();
        let transport = private_http_transport(&origin).unwrap();
        let items = gateway.pending_uploads().unwrap();
        assert_eq!(items.len(), 2);

        upload_one_media_with_transport_retention(&gateway, &transport, "token", false, &items[0])
            .await
            .unwrap();

        let remaining = gateway.pending_uploads().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].attachment_id, items[1].attachment_id);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn policy_rejected_outbox_waits_until_after_downloads() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
        let png = fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/media/valid-1x1.png"),
        )
        .unwrap();
        let source = temp.path().join("incoming.png");
        fs::write(&source, &png).unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "SIMULATED image".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fake-mms-1".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        upload_media_with_transport(&gateway, &private_http_transport(&origin).unwrap(), "token")
            .await
            .unwrap();
        assert_eq!(upload_pending(&gateway, &origin, "token").await.unwrap(), 2);
        deliver(&desktop, &state, 1);
        assert_eq!(desktop.pending_downloads().unwrap().len(), 1);

        desktop
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "local pending outbox".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fake-mms-2".into()),
                imported: false,
                attachment_ids: Vec::new(),
            })
            .unwrap();
        assert!(!desktop.pending_outbox_batch(100).unwrap().is_empty());
        state.lock().unwrap().reject_events = true;

        download_media_with_transport(
            &desktop,
            &private_http_transport(&origin).unwrap(),
            "token",
            &temp.path().join("desktop-state"),
        )
        .await
        .unwrap();
        assert!(desktop.pending_downloads().unwrap().is_empty());
        assert_eq!(
            fs::read(
                desktop
                    .open_native_plaintext(attachment.attachment_id)
                    .unwrap()
                    .path()
            )
            .unwrap(),
            png
        );
        assert!(matches!(
            upload_pending(&desktop, &origin, "token").await,
            Err(SimulatorError::Rejected(RejectedEndpoint::Outbox))
        ));
        assert!(!desktop.pending_outbox_batch(100).unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn policy_rejected_attachment_upload_is_classified_separately() {
        let state: Shared = Arc::default();
        state.lock().unwrap().reject_media = true;
        let origin = start_fake(state).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let client = client(temp.path(), "gateway", &vault, DeviceId::new());
        let source = temp.path().join("outgoing.png");
        fs::write(&source, b"ciphertext input").unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "outgoing.png")
            .unwrap();
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "attachment pending upload".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fake-mms-3".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();

        assert!(matches!(
            upload_media_with_transport(
                &client,
                &private_http_transport(&origin).unwrap(),
                "token",
            )
            .await,
            Err(SimulatorError::Rejected(RejectedEndpoint::Media))
        ));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn symlinked_download_directory_is_rejected_without_touching_its_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let external = TempDir::new().unwrap();
        let external_part = external.path().join("x.part");
        fs::write(&external_part, b"preserve").unwrap();
        fs::set_permissions(external.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let original_permissions = fs::metadata(external.path()).unwrap().permissions().mode();
        let state_dir = temp.path().join("state");
        fs::create_dir(&state_dir).unwrap();
        symlink(external.path(), state_dir.join("SIMULATED-downloads")).unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "client", &vault, DeviceId::new());
        let source = temp.path().join("incoming.png");
        fs::write(&source, b"image data").unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "symlink test".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("symlink-test-mms".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        upload_media_with_transport(&gateway, &private_http_transport(&origin).unwrap(), "token")
            .await
            .unwrap();
        upload_pending(&gateway, &origin, "token").await.unwrap();
        deliver(&desktop, &state, 1);
        assert_eq!(desktop.pending_downloads().unwrap().len(), 1);

        assert!(matches!(
            download_media_with_transport(
                &desktop,
                &private_http_transport("http://127.0.0.1:1").unwrap(),
                "token",
                &state_dir,
            )
            .await,
            Err(SimulatorError::Io)
        ));
        assert_eq!(fs::read(&external_part).unwrap(), b"preserve");
        assert_eq!(
            fs::metadata(external.path()).unwrap().permissions().mode(),
            original_permissions
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn empty_pending_downloads_skips_download_directory_setup() {
        let temp = TempDir::new().unwrap();
        let state_dir = temp.path().join("state");
        let vault = vault();
        let client = client(temp.path(), "client", &vault, DeviceId::new());

        download_media_with_transport(
            &client,
            &private_http_transport("http://127.0.0.1:1").unwrap(),
            "token",
            &state_dir,
        )
        .await
        .unwrap();
        assert!(!state_dir.join("SIMULATED-downloads").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_http_batches_replay_ingestion_and_quarantines_malformed_records() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());

        for index in 0..3 {
            gateway
                .capture_incoming_mms(IncomingMms {
                    conversation_id: None,
                    sender_address: "+15555550100".into(),
                    body: format!("batched message {index}"),
                    recipients: Vec::new(),
                    subject: None,
                    provider_message_id: Some(format!("batch-msg-{index}")),
                    imported: false,
                    attachment_ids: Vec::new(),
                })
                .unwrap();
        }
        upload_pending(&gateway, &origin, "token").await.unwrap();

        let mut replay_rows: Vec<serde_json::Value> = state
            .lock()
            .unwrap()
            .events
            .iter()
            .enumerate()
            .map(|(index, envelope)| {
                serde_json::json!({
                    "cursor": (index + 1).to_string(),
                    "envelope": envelope,
                })
            })
            .collect();
        let malformed_cursor = replay_rows.len() + 1;
        replay_rows.push(serde_json::json!({
            "cursor": malformed_cursor.to_string(),
            "envelope": { "not": "an envelope" },
        }));

        let replay_rows = Arc::new(replay_rows);
        let router = Router::new().route(
            "/v1/events",
            get({
                let replay_rows = replay_rows.clone();
                move || {
                    let replay_rows = replay_rows.clone();
                    async move {
                        Json(serde_json::json!({
                            "events": *replay_rows,
                            "next_after": null,
                        }))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let replay_origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let report = sync_http_with_transport_report(
            &desktop,
            &private_http_transport(&replay_origin).unwrap(),
            "token",
        )
        .await
        .unwrap();
        assert_eq!(report.applied, replay_rows.len() - 1);
        assert!(!report.replay_backlog);
        assert_eq!(
            desktop.receive_cursor().unwrap(),
            Cursor(malformed_cursor as u64)
        );
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resync_snapshot_uses_manifest_to_reuse_journaled_records_and_falls_back_when_unsupported()
     {
        use axum::extract::Query;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Deserialize)]
        struct SnapshotQuery {
            after: u64,
            limit: usize,
        }

        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway = client(temp.path(), "gateway", &vault, DeviceId::new());
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
        let fallback_desktop = client(temp.path(), "fallback", &vault, DeviceId::new());

        for index in 0..3 {
            gateway
                .capture_incoming_mms(IncomingMms {
                    conversation_id: None,
                    sender_address: "+15555550100".into(),
                    body: format!("manifest message {index}"),
                    recipients: Vec::new(),
                    subject: None,
                    provider_message_id: Some(format!("manifest-msg-{index}")),
                    imported: false,
                    attachment_ids: Vec::new(),
                })
                .unwrap();
        }
        upload_pending(&gateway, &origin, "token").await.unwrap();
        let all_events = state.lock().unwrap().events.clone();
        assert!(all_events.len() >= 4);

        // Pre-journal the first two records on `desktop` so manifest resync reuses them locally.
        for (index, envelope) in all_events.iter().take(2).enumerate() {
            desktop
                .ingest_raw(
                    &serde_json::to_vec(envelope).unwrap(),
                    Cursor(index as u64 + 1),
                )
                .unwrap();
        }
        desktop.apply_pending(100).unwrap();

        let manifest_entries: Vec<serde_json::Value> = all_events
            .iter()
            .enumerate()
            .map(|(index, raw)| {
                let envelope: peppy_client_core::Envelope =
                    serde_json::from_value(raw.clone()).unwrap();
                let digest = hex::encode(envelope.wire_digest().unwrap());
                let flags = u8::from(envelope.compaction.is_some())
                    | (u8::from(envelope.origin_tag.is_some()) << 1);
                serde_json::json!({
                    "cursor": (index + 1).to_string(),
                    "digest": digest,
                    "flags": flags,
                })
            })
            .collect();
        let snapshot_records: Vec<serde_json::Value> = all_events
            .iter()
            .enumerate()
            .map(|(index, envelope)| {
                serde_json::json!({
                    "cursor": (index + 1).to_string(),
                    "envelope": envelope,
                })
            })
            .collect();

        let manifest_calls = Arc::new(AtomicUsize::new(0));
        let downloaded_cursors = Arc::new(Mutex::new(Vec::<u64>::new()));
        let fail_manifest = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let total_records = all_events.len();

        let router = Router::new()
            .route(
                "/v1/snapshot",
                get(move || async move {
                    Json(serde_json::json!({
                        "high_water_cursor": total_records.to_string(),
                        "record_count": total_records.to_string(),
                        "compaction_supported": false,
                        "manifest_supported": true,
                    }))
                }),
            )
            .route(
                "/v1/snapshot/manifest",
                get({
                    let manifest_entries = Arc::new(manifest_entries);
                    let manifest_calls = manifest_calls.clone();
                    let fail_manifest = fail_manifest.clone();
                    move |Query(query): Query<SnapshotQuery>| {
                        let manifest_entries = manifest_entries.clone();
                        let manifest_calls = manifest_calls.clone();
                        let fail_manifest = fail_manifest.clone();
                        async move {
                            manifest_calls.fetch_add(1, Ordering::SeqCst);
                            if fail_manifest.load(Ordering::SeqCst) {
                                return StatusCode::NOT_FOUND.into_response();
                            }
                            let entries: Vec<_> = manifest_entries
                                .iter()
                                .skip(query.after as usize)
                                .take(query.limit)
                                .cloned()
                                .collect();
                            Json(serde_json::json!({ "entries": entries })).into_response()
                        }
                    }
                }),
            )
            .route(
                "/v1/snapshot/records",
                get({
                    let snapshot_records = Arc::new(snapshot_records);
                    let downloaded_cursors = downloaded_cursors.clone();
                    move |Query(query): Query<SnapshotQuery>| {
                        let snapshot_records = snapshot_records.clone();
                        let downloaded_cursors = downloaded_cursors.clone();
                        async move {
                            let records: Vec<_> = snapshot_records
                                .iter()
                                .skip(query.after as usize)
                                .take(query.limit)
                                .cloned()
                                .collect();
                            let mut log = downloaded_cursors.lock().unwrap();
                            for row in &records {
                                log.push(row["cursor"].as_str().unwrap().parse().unwrap());
                            }
                            Json(serde_json::json!({ "records": records }))
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let snapshot_origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let transport = private_http_transport(&snapshot_origin).unwrap();

        let applied = resync_snapshot_with_transport(&desktop, &transport, "token")
            .await
            .unwrap();
        assert_eq!(applied, total_records - 2);
        assert_eq!(manifest_calls.load(Ordering::SeqCst), 1);
        let expected_missing: Vec<u64> = (3..=total_records as u64).collect();
        assert_eq!(
            *downloaded_cursors.lock().unwrap(),
            expected_missing,
            "manifest resync must reuse already-journaled records 1..=2 without re-downloading them"
        );
        assert_eq!(
            desktop.receive_cursor().unwrap(),
            Cursor(total_records as u64)
        );

        // When /v1/snapshot/manifest returns 404, import_snapshot falls back cleanly to full records.
        downloaded_cursors.lock().unwrap().clear();
        fail_manifest.store(true, Ordering::SeqCst);
        let fallback_applied =
            resync_snapshot_with_transport(&fallback_desktop, &transport, "token")
                .await
                .unwrap();
        assert_eq!(fallback_applied, total_records);
        let expected_all: Vec<u64> = (1..=total_records as u64).collect();
        assert_eq!(*downloaded_cursors.lock().unwrap(), expected_all);
        assert_eq!(
            fallback_desktop.receive_cursor().unwrap(),
            Cursor(total_records as u64)
        );
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn route_fenced_effect_leaves_a_foreign_sim_command_pending() {
        let state: Shared = Arc::default();
        let origin = start_fake(state.clone()).await;
        let temp = TempDir::new().unwrap();
        let vault = vault();
        let gateway_id = DeviceId::new();
        let gateway = client(temp.path(), "gateway", &vault, gateway_id);
        let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
        let queued = desktop
            .queue_send(
                OutgoingSms {
                    conversation_id: ConversationId::new(),
                    recipients: vec!["+15555550100".into()],
                    body: "SIMULATED foreign route".into(),
                },
                GatewayRoute::Carrier {
                    gateway_device_id: gateway_id,
                    subscription_id: "sim-foreign".into(),
                },
            )
            .unwrap();
        assert_eq!(upload_pending(&desktop, &origin, "token").await.unwrap(), 2);
        deliver(&gateway, &state, 1);
        let effects = effects_path(temp.path());

        assert!(
            !run_one_carrier_effect_for_route(&gateway, &effects, "sim-active", false).unwrap()
        );
        assert!(
            !effects.exists(),
            "a foreign route produced a carrier effect"
        );
        let pending = gateway.pending_commands().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].command_id, queued.command_id);

        assert!(
            run_one_carrier_effect_for_route(&gateway, &effects, "sim-foreign", false).unwrap()
        );
        assert_eq!(
            fs::read_to_string(&effects).unwrap().trim(),
            queued.command_id.0.to_string()
        );
        assert!(gateway.pending_commands().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn selected_effects_preserve_journal_and_attempt_boundaries() {
        for routed in [false, true] {
            let state: Shared = Arc::default();
            let origin = start_fake(state.clone()).await;
            let temp = TempDir::new().unwrap();
            let vault = vault();
            let gateway_id = DeviceId::new();
            let gateway = client(temp.path(), "gateway", &vault, gateway_id);
            let desktop = client(temp.path(), "desktop", &vault, DeviceId::new());
            let effects = effects_path(temp.path());
            let run = |client: &Client, path: &Path, crash| {
                if routed {
                    run_one_carrier_effect_for_route(client, path, "sim", crash)
                } else {
                    run_one_carrier_effect(client, path, crash)
                }
            };

            assert!(!run(&gateway, &effects, false).unwrap());
            assert!(!effects.exists());
            for body in ["sent", "crash", "io error"] {
                desktop
                    .queue_send(
                        OutgoingSms {
                            conversation_id: ConversationId::new(),
                            recipients: vec!["+15555550100".into()],
                            body: body.into(),
                        },
                        GatewayRoute::Carrier {
                            gateway_device_id: gateway_id,
                            subscription_id: "sim".into(),
                        },
                    )
                    .unwrap();
            }
            assert_eq!(upload_pending(&desktop, &origin, "token").await.unwrap(), 4);
            deliver(&gateway, &state, 1);
            let pending = gateway.pending_commands().unwrap();
            let ids: Vec<_> = pending.iter().map(|command| command.command_id).collect();
            assert_eq!(ids.len(), 3);
            assert!(!run_one_carrier_effect_for_route(&gateway, &effects, "wrong", false).unwrap());
            assert!(!effects.exists());
            assert!(run(&gateway, &effects, false).unwrap());
            assert_eq!(
                fs::read(&effects).unwrap(),
                format!("{}\n", ids[0].0).as_bytes()
            );
            assert!(run(&gateway, &effects, true).unwrap());
            assert_eq!(
                fs::read(&effects).unwrap(),
                format!("{}\n{}\n", ids[0].0, ids[1].0).as_bytes()
            );
            assert!(matches!(
                run(&gateway, temp.path(), false),
                Err(SimulatorError::Io)
            ));
            drop(gateway);
            let reopened = client(temp.path(), "gateway", &vault, gateway_id);
            assert!(matches!(
                reopened.begin_send_attempt(ids[0]).unwrap(),
                PermitDecision::AlreadyAttempted(peppy_client_core::SendState::Sent)
            ));
            for id in &ids[1..] {
                assert!(matches!(
                    reopened.begin_send_attempt(*id).unwrap(),
                    PermitDecision::AlreadyAttempted(peppy_client_core::SendState::OutcomeUnknown)
                ));
            }
            assert!(!run(&reopened, &effects, false).unwrap());
        }
    }
}
