//! Durable sync surfaces: retained replay, immutable ciphertext snapshots,
//! pending command references and the in-process outbox/retention maintenance.
//!
//! The server only stores and orders opaque envelopes. Snapshot records are
//! `cursor + Envelope`; clients stage-import them and never execute historical
//! commands from a snapshot.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};
use serde_json::{Value, json, value::RawValue};
use sqlx::{PgPool, Postgres, Row, Transaction};
use tokio::sync::broadcast;
use uuid::Uuid;

use super::{
    ApiError, ApiResult, ApiState, Operation, Principal, WIRE_FLAG_COMPACTION,
    WIRE_FLAG_ORIGIN_TAG, WIRE_FLAG_OWNER_ONLY, WIRE_FLAG_PUBLISHER_PIN, auth_with_mode, authorize,
    database_unavailable,
};
use crate::storage::Storage;

mod compaction;
mod maintenance;
mod replay;
mod snapshot;
#[cfg(test)]
mod tests;

pub use compaction::*;
pub use maintenance::*;
pub(in crate::api) use replay::*;
pub(in crate::api) use snapshot::*;

pub(super) const MAX_PAGE: u16 = 200;

const MAX_MANIFEST_PAGE: u16 = 5_000;

/// Serialized-envelope byte budget for one replay, snapshot or WebSocket page.
/// The first row is always included, so a page always advances; a single
/// envelope is at most ~1.4 MB of JSON.
pub(super) const PAGE_BYTE_BUDGET: i64 = 8 * 1024 * 1024;

const DEFAULT_PAGE: u16 = 100;

/// Upper bound on transport-log rows removed for one vault per maintenance pass.
const PRUNE_BATCH_ROWS: i64 = 10_000;

/// Upper bound on transport-log rows removed per transaction while pruning one vault,
/// releasing `vaults FOR UPDATE` between chunks so concurrent ingests can interleave.
const PRUNE_TX_CHUNK_ROWS: i64 = 1_000;

/// Upper bound on vaults examined per maintenance pass.
const PRUNE_BATCH_VAULTS: i64 = 100;

/// Clamp for interval arithmetic so configured durations cannot overflow PostgreSQL.
const MAX_INTERVAL_MILLIS: i64 = 10 * 365 * 86_400 * 1_000;

/// Transport timing and retention policy. `router` derives it from the
/// environment; tests and embedders can pass explicit values.
#[derive(Clone, Debug)]
pub struct TransportOptions {
    /// Transport-log replay retention (default 30 days): the longest history is kept. Cursors below the replay floor receive `resync_required`.
    pub replay_retention: Duration,
    /// How often a live WebSocket rescans committed rows without any notice.
    pub durable_replay_interval: Duration,
    /// Time allowed for the client hello after the upgrade.
    pub hello_timeout: Duration,
    /// Time allowed for one frame write before the socket is closed for backpressure.
    pub send_timeout: Duration,
    /// Cadence for WebSocket control Pings while a peer is present.
    pub heartbeat_interval: Duration,
    /// Cadence for adaptive WebSocket control Pings while a device is alone.
    pub idle_heartbeat_interval: Duration,
    /// Outbox drain cadence.
    pub outbox_drain_interval: Duration,
    /// Maximum outbox jobs claimed or deleted per drain pass.
    pub outbox_batch_size: i64,
    /// How long delivered outbox references are kept before deletion.
    pub outbox_delivered_retention: Duration,
    /// Transport-log pruning cadence.
    pub replay_prune_interval: Duration,
    /// Storage cleanup cadence (expired reservations/copies and queued deletes).
    pub storage_cleanup_interval: Duration,
    /// Maximum rows retired and objects deleted per storage cleanup pass.
    pub storage_cleanup_batch: i64,
}

impl Default for TransportOptions {
    fn default() -> Self {
        Self {
            replay_retention: Duration::from_secs(
                u64::from(crate::config::DEFAULT_REPLAY_RETENTION_DAYS) * 86_400,
            ),
            durable_replay_interval: Duration::from_secs(5),
            hello_timeout: Duration::from_secs(10),
            send_timeout: Duration::from_secs(10),
            heartbeat_interval: Duration::from_secs(20),
            idle_heartbeat_interval: Duration::from_secs(50),
            outbox_drain_interval: Duration::from_secs(1),
            outbox_batch_size: 256,
            outbox_delivered_retention: Duration::from_secs(3_600),
            replay_prune_interval: Duration::from_secs(300),
            storage_cleanup_interval: Duration::from_secs(30),
            storage_cleanup_batch: 16,
        }
    }
}

fn interval_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis())
        .unwrap_or(i64::MAX)
        .min(MAX_INTERVAL_MILLIS)
}

/// Parses a decimal cursor string. Cursors are non-negative JSON strings.
pub(super) fn parse_cursor(value: &str) -> ApiResult<i64> {
    value
        .parse::<i64>()
        .ok()
        .filter(|cursor| *cursor >= 0)
        .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_cursor"))
}

fn page_limit(limit: Option<u16>) -> i64 {
    i64::from(limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE))
}

/// A cursor the transport log cannot serve. Clients recover with a snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Resync {
    pub reason: ResyncReason,
    pub high_water: i64,
    pub replay_floor: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResyncReason {
    /// The cursor is older than retained transport history.
    CursorExpired,
    /// The cursor is beyond current server state, for example after a restore/rollback.
    CursorAhead,
    /// Physical compaction changed the retained snapshot set since the cut began.
    CompactionGenerationChanged,
}

impl ResyncReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::CursorExpired => "cursor_expired",
            Self::CursorAhead => "cursor_ahead",
            Self::CompactionGenerationChanged => "compaction_generation_changed",
        }
    }
}

impl Resync {
    fn classify(cursor: i64, high_water: i64, replay_floor: i64) -> Option<Self> {
        let reason = if cursor > high_water {
            ResyncReason::CursorAhead
        } else if cursor < replay_floor {
            ResyncReason::CursorExpired
        } else {
            return None;
        };
        Some(Self {
            reason,
            high_water,
            replay_floor,
        })
    }

    fn fields(&self) -> serde_json::Map<String, Value> {
        let mut fields = serde_json::Map::new();
        fields.insert("reason".into(), json!(self.reason.as_str()));
        fields.insert(
            "high_water_cursor".into(),
            json!(self.high_water.to_string()),
        );
        fields.insert(
            "replay_floor_cursor".into(),
            json!(self.replay_floor.to_string()),
        );
        fields.insert("snapshot_path".into(), json!("/v1/snapshot"));
        fields
    }

    /// WebSocket frame sent immediately before close code 4409.
    pub(super) fn ws_frame(&self) -> String {
        let mut fields = self.fields();
        fields.insert("type".into(), json!("resync_required"));
        Value::Object(fields).to_string()
    }
}

impl IntoResponse for Resync {
    fn into_response(self) -> Response {
        let mut fields = self.fields();
        fields.insert("code".into(), json!("resync_required"));
        (StatusCode::CONFLICT, Json(Value::Object(fields))).into_response()
    }
}

/// Current vault watermarks read inside the caller's transaction.
struct Watermarks {
    high_water: i64,
    replay_floor: i64,
    compaction_generation: i64,
}

async fn watermarks(
    tx: &mut Transaction<'_, Postgres>,
    vault: Uuid,
) -> Result<Watermarks, sqlx::Error> {
    let row = sqlx::query("SELECT next_cursor,replay_floor_cursor,compaction_generation FROM vaults WHERE vault_id=$1")
        .bind(vault)
        .fetch_one(&mut **tx)
        .await?;
    Ok(Watermarks {
        high_water: row.get("next_cursor"),
        replay_floor: row.get("replay_floor_cursor"),
        compaction_generation: row.get("compaction_generation"),
    })
}

async fn read_only_snapshot(
    db: &PgPool,
    vault: Uuid,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    crate::scope::begin_read_only_repeatable(db, vault).await
}
