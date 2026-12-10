//! Durable, vault-scoped MMS provider-history lifecycle.
//!
//! The Android reader owns provider I/O; this module owns the frozen baseline, progress, capacity
//! pauses, and bounded fair retries. It deliberately never changes a source generation: reused
//! provider IDs need scanner evidence, not a guessed destructive deduplication.

use super::*;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::{Deserialize, Serialize};

pub const MAX_MMS_BACKFILL_RECHECK: usize = 32;
pub const MMS_COMPLETED_RECHECK_REST_MS: i64 = 24 * 60 * 60 * 1000;
const MMS_RECHECK_BACKOFF_MS: i64 = 15 * 60 * 1000;
const MMS_RECHECK_MAX_BACKOFF_MS: i64 = 24 * 60 * 60 * 1000;
const MMS_AWAITING_PROVIDER_BACKOFF_MS: i64 = 15 * 60 * 1000;
const MMS_AWAITING_PROVIDER_IMMEDIATE_OBSERVATIONS: i64 = 2;
/// Provider-change hints may immediately retry at most this many ordinary failures.
const MMS_PROVIDER_CHANGE_RESET_MAX_FAILURES: i64 = 2;
const LIVE_GAP_THRESHOLD_IDS: u64 = 500;
// Pending candidates are the newest rows by local order; the fair sort then runs over at most this
// many rows, so completed history never enters the recheck sort.
// One bounded live provider page can add a message, preview, binding and demand records for each
// attachment. Keep additional room for SMS/status records that core cannot classify here.
const LIVE_SNAPSHOT_RECORD_HEADROOM: u64 =
    (MAX_MMS_BACKFILL_RECHECK as u64) * ((MAX_MMS_ATTACHMENTS as u64) * 2 + 3) + 512;
const SNAPSHOT_COUNT_META: &str = "mms_recovery_snapshot_record_count";
const SNAPSHOT_HIGH_WATER_META: &str = "mms_recovery_snapshot_high_water";
const SNAPSHOT_ACKS_META: &str = "mms_recovery_acks_since_cut";
const PAUSE_RECOVERY_CAPACITY: &str = "recovery_capacity";
const PAUSE_LOCAL_CAPACITY: &str = "local_capacity";
const PAUSE_REMOTE_STORAGE: &str = "remote_storage";
const RECOVERY_RECORD_RESERVE: u64 = 10_000;
const RECOVERY_BYTE_RESERVE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MmsBackfillPhase {
    Live,
    LiveGap,
    ProviderRescan,
    History,
    Recheck,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MmsBackfillPause {
    /// The snapshot hard limit is reached. No acquisition can safely be admitted.
    AbsoluteRecoveryCapacity,
    RecoveryCapacity,
    LocalCapacity,
    RemoteStorage,
}

impl MmsBackfillPause {
    fn code(self) -> &'static str {
        match self {
            Self::AbsoluteRecoveryCapacity => "absolute_recovery_capacity",
            Self::RecoveryCapacity => PAUSE_RECOVERY_CAPACITY,
            Self::LocalCapacity => PAUSE_LOCAL_CAPACITY,
            Self::RemoteStorage => PAUSE_REMOTE_STORAGE,
        }
    }

    fn parse(value: Option<String>) -> Result<Option<Self>, Error> {
        value
            .map(|value| match value.as_str() {
                "absolute_recovery_capacity" => Ok(Self::AbsoluteRecoveryCapacity),
                PAUSE_RECOVERY_CAPACITY => Ok(Self::RecoveryCapacity),
                PAUSE_LOCAL_CAPACITY => Ok(Self::LocalCapacity),
                PAUSE_REMOTE_STORAGE => Ok(Self::RemoteStorage),
                _ => Err(Error::Database),
            })
            .transpose()
    }
}

/// Host evidence for one provider recheck attempt. The core deliberately does not infer this from
/// a planned request: provider reads and their result belong to the Android host.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MmsBackfillRecheckOutcome {
    /// The host reread a completed provider row and confirmed it remains complete.
    Verified,
    Progress,
    UnchangedUnavailable,
    UnchangedPartUnavailable,
    TransientFailure,
    ProviderChanged,
    /// Carrier content is still arriving. The first observations stay immediately due, then the
    /// row rests on a fixed interval so the provider is not re-read on every pass.
    AwaitingProvider,
}

/// Conditions that affect whether maintenance work may run. They are host facts, not guesses.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct MmsBackfillRecheckConditions {
    pub charging: bool,
    pub capacity_changed: bool,
    pub explicit_refresh: bool,
    /// A debounced provider observer hint. This resets at most one pending recheck budget.
    #[serde(default)]
    pub provider_changed: bool,
}

/// Install-scoped preference data imported once before the first Rust-driven plan.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct MmsLegacyBackfillState {
    /// `None` is an absent preference; `Some("0")` is an explicit provider baseline.
    pub history_baseline: Option<String>,
    pub import_history: Option<bool>,
    pub recheck_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct MmsBackfillScanPlan {
    pub phase: MmsBackfillPhase,
    pub source_generation: String,
    pub subscription_id: String,
    /// Last acknowledged provider ID, if a page is resumable.
    pub cursor: Option<String>,
    pub provider_rescan_token: Option<String>,
    pub live_gap_token: Option<String>,
    pub descending: bool,
    pub history_floor: Option<String>,
    /// Frozen maximum ID for history/recheck classification; absent only before initialization.
    pub history_upper_bound: Option<String>,
    pub history_complete: bool,
    pub pause: Option<MmsBackfillPause>,
    /// Phase-specific execution decision. `pause` remains the diagnostic reason.
    pub paused: bool,
    /// Hosts must never exceed this request count for a recheck pass.
    pub budget: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct MmsBackfillRecheckRequest {
    #[serde(default)]
    pub acquisition_id: String,
    pub provider_message_id: String,
    pub direction: Direction,
    #[serde(default = "default_recheck_state")]
    pub state: MmsAcquisitionState,
}

fn default_recheck_state() -> MmsAcquisitionState {
    MmsAcquisitionState::Pending
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct MmsBackfillRecheck {
    pub requests: Vec<MmsBackfillRecheckRequest>,
    /// Opaque durable fairness cursor. `None` means the next call begins a fresh round.
    pub cursor: Option<String>,
    pub budget: usize,
    /// A host may schedule one more bounded pass only for actual due work, never housekeeping.
    #[serde(default)]
    pub continuation_due: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct MmsBackfillStatus {
    pub baseline_initialized: bool,
    pub history_upper_bound: Option<String>,
    pub history_complete: bool,
    pub pause: Option<MmsBackfillPause>,
    pub pending_count: u64,
    pub quarantined_count: u64,
    pub recheck_cursor: Option<String>,
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mms_backfill_scopes(
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           history_upper_bound TEXT,
           history_complete INTEGER NOT NULL DEFAULT 0,
           pause_reason TEXT,
           pending_recheck_cursor TEXT,
           migration_done INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY(source_generation, subscription_id)
         );",
    )?;
    // Kept outside the main schema migrations so a restored database gains the additive lifecycle
    // state during normal core initialization without rewriting acquisition rows.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mms_backfill_recheck_state(
           acquisition_id TEXT PRIMARY KEY,
           next_due_at_ms INTEGER NOT NULL DEFAULT 0,
           failure_count INTEGER NOT NULL DEFAULT 0,
           last_reason TEXT
         );
         CREATE TABLE IF NOT EXISTS mms_backfill_recheck_attempts(
           acquisition_id TEXT PRIMARY KEY,
           attempted_at_ms INTEGER NOT NULL
         );",
    )?;
    // An explicit provider rescan is independent from ordinary history progress. Keeping its
    // frozen bound and cursor in a separate table prevents a delayed host page from rewinding or
    // completing the ordinary lifecycle.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mms_backfill_provider_rescans(
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           upper_bound TEXT NOT NULL,
           cursor TEXT,
           token TEXT NOT NULL,
           PRIMARY KEY(source_generation, subscription_id)
         );",
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mms_live_gaps(
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           upper_bound TEXT NOT NULL,
           floor TEXT NOT NULL,
           cursor TEXT,
           token TEXT NOT NULL,
           PRIMARY KEY(source_generation, subscription_id)
         );",
    )?;
    // Completed-sweep keyset order is (length, provider id, local order), descending. The exact
    // scope and provider-wide queries each use their own index so neither needs a temp sort.
    conn.execute_batch(
        "DROP INDEX IF EXISTS mms_acquisitions_completed_provider_numeric;
         DROP INDEX IF EXISTS mms_acquisitions_completed_provider_numeric_wide;
         CREATE INDEX IF NOT EXISTS mms_acquisitions_completed_sweep
           ON mms_acquisitions(source_generation,subscription_id,state,length(provider_message_id) DESC,provider_message_id DESC,local_order DESC);
         CREATE INDEX IF NOT EXISTS mms_acquisitions_completed_sweep_wide
           ON mms_acquisitions(source_generation,state,length(provider_message_id) DESC,provider_message_id DESC,local_order DESC);",
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mms_backfill_completed_sweeps(
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           started_at_ms INTEGER NOT NULL DEFAULT 0,
           completed_at_ms INTEGER,
           cursor_len INTEGER,
           cursor_provider TEXT,
           cursor_order INTEGER,
           batch_len INTEGER,
           batch_provider TEXT,
           batch_order INTEGER,
           PRIMARY KEY(source_generation, subscription_id)
         );
         CREATE TABLE IF NOT EXISTS mms_backfill_completed_claims(
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           acquisition_id TEXT NOT NULL,
           PRIMARY KEY(source_generation, subscription_id, acquisition_id)
         );
         CREATE INDEX IF NOT EXISTS mms_backfill_completed_claims_acquisition
           ON mms_backfill_completed_claims(acquisition_id);",
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mms_backfill_recheck_cursors(
           source_generation TEXT NOT NULL,
           subscription_id TEXT NOT NULL,
           pending_cursor INTEGER NOT NULL DEFAULT 0,
           completed_cursor INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY(source_generation, subscription_id)
         );",
    )?;
    Ok(())
}

impl Client {
    /// Authenticated snapshot cut observed by the host. Historical local journal/outbox rows are
    /// not a server retention inventory: compacted records may remain locally forever.
    pub fn record_recovery_snapshot_capacity(
        &self,
        high_water: Cursor,
        record_count: u64,
    ) -> Result<(), Error> {
        if record_count > high_water.0 {
            return Err(Error::InvalidRequest("snapshot record count"));
        }
        to_i64(high_water.0)?;
        to_i64(record_count)?;
        let mut store = self.lock()?;
        let old_high = get_meta(&store.conn, SNAPSHOT_HIGH_WATER_META)?
            .and_then(|value| value.parse::<u64>().ok());
        if old_high.is_some_and(|old| old > high_water.0)
            || (old_high == Some(high_water.0)
                && get_meta(&store.conn, SNAPSHOT_COUNT_META)?.as_deref()
                    == Some(record_count.to_string().as_str())
                && get_meta(&store.conn, SNAPSHOT_ACKS_META)?.as_deref() == Some("0"))
        {
            return Ok(());
        }
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_snapshot_capacity(&tx, high_water.0, record_count)?;
        tx.commit()?;
        Ok(())
    }
    /// Imports preference state exactly once. Preferences remain untouched for rollback safety.
    pub fn migrate_mms_backfill_state(
        &self,
        generation: &str,
        scope: &str,
        legacy: MmsLegacyBackfillState,
    ) -> Result<(), Error> {
        validate_scope(generation, scope)?;
        let history_baseline = legacy
            .history_baseline
            .as_deref()
            .map(|value| legacy_id(value, "MMS baseline"))
            .transpose()?;
        if legacy
            .recheck_cursor
            .as_deref()
            .is_some_and(|cursor| cursor.is_empty() || cursor.len() > MAX_PROVIDER_ID_BYTES)
        {
            return Err(Error::InvalidRequest("MMS recheck cursor"));
        }
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM mms_backfill_scopes WHERE source_generation=? AND subscription_id=?)",
            params![generation, scope],
            |row| row.get(0),
        )?;
        if !exists {
            let recheck_cursor =
                resolve_legacy_recheck_cursor(&tx, generation, legacy.recheck_cursor.as_deref())?;
            // Android's old preference defaults false both before an import is requested and after
            // it finishes. It is not completion evidence; only an exhausted Rust-owned scan may
            // mark history complete.
            tx.execute(
                "INSERT INTO mms_backfill_scopes(source_generation,subscription_id,history_upper_bound,history_complete,pending_recheck_cursor,migration_done,history_descending) VALUES(?,?,?,?,?,1,1)",
                params![generation, scope, history_baseline, false, recheck_cursor],
            )?;
            if let Some(bound) = history_baseline {
                ensure_checkpoint(&tx, generation, scope, false, &bound)?;
                ensure_checkpoint(&tx, generation, scope, true, "")?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically freezes an absent baseline and returns every bounded scan phase.
    pub fn plan_mms_backfill_scans(
        &self,
        generation: &str,
        scope: &str,
        observed_max_id: &str,
    ) -> Result<Vec<MmsBackfillScanPlan>, Error> {
        validate_scope(generation, scope)?;
        validate_id(observed_max_id, "MMS observed maximum")?;
        let pending_bytes = self.mms_pending_media_bytes()?;
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        normalize_stored_history_state(&tx, generation, scope)?;
        ensure_scope(&tx, generation, scope, observed_max_id)?;
        let (baseline, complete, pause, recheck_cursor, descending, floor, history_cursor) =
            scope_row(&tx, generation, scope)?;
        let baseline = baseline.ok_or(Error::Database)?;
        rewind_live_checkpoint_on_regression(&tx, generation, scope, observed_max_id)?;
        let pause = refresh_local_pause(&tx, generation, scope, pending_bytes, pause)?;
        let gate_open = if complete {
            true
        } else {
            crate::initial_replay::caught_up(&tx)?
                && crate::history_import::history_import_gate_open(
                    &tx,
                    crate::notifications::now_ms(),
                )?
        };
        let outbox_backpressured =
            !complete && crate::history_import::outbox_backpressures_history(&tx)?;
        let live_gap = open_live_gap(&tx, generation, scope, observed_max_id)?;
        let live = checkpoint(&tx, generation, scope, false)?;
        let history = checkpoint(&tx, generation, scope, true)?;
        let provider_rescan = provider_rescan(&tx, generation, scope)?;
        let (provider_rescan_gate_open, provider_rescan_outbox_backpressured) =
            if provider_rescan.is_some() {
                (
                    crate::history_import::history_import_gate_open(
                        &tx,
                        crate::notifications::now_ms(),
                    )?,
                    crate::history_import::outbox_backpressures_history(&tx)?,
                )
            } else {
                (true, false)
            };
        tx.commit()?;
        let mut plans = vec![MmsBackfillScanPlan {
            phase: MmsBackfillPhase::Live,
            source_generation: generation.into(),
            subscription_id: scope.into(),
            cursor: live,
            provider_rescan_token: None,
            live_gap_token: None,
            descending: false,
            history_floor: None,
            history_upper_bound: Some(baseline.clone()),
            history_complete: complete,
            pause,
            // Live capture is delivery, as SMS and link RCS are: only local pressure stops it.
            // Imported history stops at the snapshot ceiling, not live capture.
            paused: matches!(pause, Some(MmsBackfillPause::LocalCapacity)),
            budget: MAX_MMS_BACKFILL_RECHECK,
        }];
        if let Some(gap) = live_gap {
            plans.push(MmsBackfillScanPlan {
                phase: MmsBackfillPhase::LiveGap,
                source_generation: generation.into(),
                subscription_id: scope.into(),
                cursor: gap.cursor,
                provider_rescan_token: None,
                live_gap_token: Some(gap.token),
                descending: true,
                history_floor: Some(gap.floor),
                history_upper_bound: Some(gap.upper_bound),
                history_complete: complete,
                pause,
                paused: matches!(pause, Some(MmsBackfillPause::LocalCapacity)),
                budget: MAX_MMS_BACKFILL_RECHECK,
            });
        }
        if let Some((upper_bound, cursor, token)) = provider_rescan {
            plans.push(MmsBackfillScanPlan {
                phase: MmsBackfillPhase::ProviderRescan,
                source_generation: generation.into(),
                subscription_id: scope.into(),
                cursor,
                provider_rescan_token: Some(token),
                live_gap_token: None,
                descending: true,
                history_floor: None,
                history_upper_bound: Some(upper_bound),
                history_complete: complete,
                pause,
                paused: pause.is_some()
                    || !provider_rescan_gate_open
                    || provider_rescan_outbox_backpressured,
                budget: MAX_MMS_BACKFILL_RECHECK,
            });
        }
        plans.extend([
            MmsBackfillScanPlan {
                phase: MmsBackfillPhase::History,
                source_generation: generation.into(),
                subscription_id: scope.into(),
                cursor: if descending { history_cursor } else { history },
                provider_rescan_token: None,
                live_gap_token: None,
                descending,
                history_floor: floor,
                history_upper_bound: Some(baseline),
                history_complete: complete,
                pause,
                paused: pause.is_some() || !gate_open || outbox_backpressured,
                budget: MAX_MMS_BACKFILL_RECHECK,
            },
            MmsBackfillScanPlan {
                phase: MmsBackfillPhase::Recheck,
                source_generation: generation.into(),
                subscription_id: scope.into(),
                cursor: recheck_cursor,
                provider_rescan_token: None,
                live_gap_token: None,
                descending: false,
                history_floor: None,
                history_upper_bound: None,
                history_complete: complete,
                pause,
                // Never paused by capacity: at the ceiling, selection excludes imported rows instead.
                paused: false,
                budget: MAX_MMS_BACKFILL_RECHECK,
            },
        ]);
        Ok(plans)
    }

    /// Starts one explicit, frozen-bound provider sweep without touching ordinary live/history
    /// checkpoints. Repeating an active request preserves its original bound and cursor.
    pub fn request_mms_provider_rescan(
        &self,
        generation: &str,
        scope: &str,
        observed_max_id: &str,
    ) -> Result<bool, Error> {
        validate_scope(generation, scope)?;
        validate_id(observed_max_id, "MMS observed maximum")?;
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initialized: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM mms_backfill_scopes WHERE source_generation=? AND subscription_id=? AND history_upper_bound IS NOT NULL)",
                params![generation, scope],
                |row| row.get(0),
            )?;
        if !initialized {
            return Err(Error::InvalidRequest("MMS backfill scope"));
        }
        let inserted = tx.execute(
            "INSERT INTO mms_backfill_provider_rescans(source_generation,subscription_id,upper_bound,token)
             VALUES(?,?,?,?) ON CONFLICT(source_generation,subscription_id) DO NOTHING",
            params![generation, scope, observed_max_id, uuid::Uuid::new_v4().to_string()],
        )?;
        tx.commit()?;
        Ok(inserted != 0)
    }

    /// Atomically commits one fenced provider-rescan page after its imported acquisitions are durable.
    pub fn commit_mms_provider_rescan_page(
        &self,
        generation: &str,
        scope: &str,
        token: &str,
        expected_cursor: Option<&str>,
        last_durable_id: Option<&str>,
        exhausted: bool,
    ) -> Result<bool, Error> {
        validate_scope(generation, scope)?;
        if token.is_empty() || token.len() > 256 {
            return Err(Error::InvalidRequest("MMS provider rescan token"));
        }
        for id in [expected_cursor, last_durable_id].into_iter().flatten() {
            validate_id(id, "MMS checkpoint")?;
        }
        if !exhausted && last_durable_id.is_none() {
            return Err(Error::InvalidRequest("MMS provider rescan page"));
        }
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((upper_bound, cursor, stored_token)) = provider_rescan(&tx, generation, scope)?
        else {
            tx.commit()?;
            return Ok(false);
        };
        if stored_token != token || cursor.as_deref() != expected_cursor {
            tx.commit()?;
            return Ok(false);
        }
        if let Some(last_durable_id) = last_durable_id
            && !crate::history_import::advances_descending_cursor(
                cursor.as_deref(),
                None,
                &upper_bound,
                last_durable_id,
            )?
        {
            tx.commit()?;
            return Ok(false);
        }
        if exhausted {
            tx.execute(
                "DELETE FROM mms_backfill_provider_rescans WHERE source_generation=? AND subscription_id=? AND token=?",
                params![generation, scope, token],
            )?;
        } else {
            tx.execute(
                "UPDATE mms_backfill_provider_rescans SET cursor=? WHERE source_generation=? AND subscription_id=? AND token=? AND cursor IS ?",
                params![last_durable_id, generation, scope, token, expected_cursor],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Atomically commits one fenced descending live-gap page after its live acquisitions are durable.
    pub fn commit_mms_live_gap_page(
        &self,
        generation: &str,
        scope: &str,
        token: &str,
        expected_cursor: Option<&str>,
        last_durable_id: Option<&str>,
        exhausted: bool,
    ) -> Result<bool, Error> {
        validate_scope(generation, scope)?;
        if token.is_empty() || token.len() > 256 {
            return Err(Error::InvalidRequest("MMS live gap token"));
        }
        for id in [expected_cursor, last_durable_id].into_iter().flatten() {
            validate_id(id, "MMS live gap cursor")?;
        }
        if !exhausted && last_durable_id.is_none() {
            return Err(Error::InvalidRequest("MMS live gap page"));
        }
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(gap) = live_gap(&tx, generation, scope)? else {
            tx.commit()?;
            return Ok(false);
        };
        if gap.token != token || gap.cursor.as_deref() != expected_cursor {
            tx.commit()?;
            return Ok(false);
        }
        if let Some(last) = last_durable_id
            && !crate::history_import::advances_descending_cursor(
                gap.cursor.as_deref(),
                Some(&gap.floor),
                &gap.upper_bound,
                last,
            )?
        {
            tx.commit()?;
            return Ok(false);
        }
        if exhausted {
            tx.execute(
                "DELETE FROM mms_live_gaps WHERE source_generation=? AND subscription_id=? AND token=?",
                params![generation, scope, token],
            )?;
        } else {
            tx.execute(
                "UPDATE mms_live_gaps SET cursor=? WHERE source_generation=? AND subscription_id=? AND token=? AND cursor IS ?",
                params![last_durable_id, generation, scope, token, expected_cursor],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Acknowledges a provider page after its acquisitions are durable. Recheck uses its own fair
    /// cursor and cannot be advanced through this method.
    pub fn advance_mms_backfill_page(
        &self,
        generation: &str,
        scope: &str,
        phase: MmsBackfillPhase,
        provider_id: &str,
    ) -> Result<(), Error> {
        validate_scope(generation, scope)?;
        validate_id(provider_id, "MMS checkpoint")?;
        let imported = match phase {
            MmsBackfillPhase::Live => false,
            MmsBackfillPhase::LiveGap => {
                return Err(Error::InvalidRequest("MMS live gap checkpoint"));
            }
            MmsBackfillPhase::History => true,
            MmsBackfillPhase::ProviderRescan => {
                return Err(Error::InvalidRequest("MMS provider rescan checkpoint"));
            }
            MmsBackfillPhase::Recheck => {
                return Err(Error::InvalidRequest("MMS recheck checkpoint"));
            }
        };
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (baseline, _, _, _, descending, floor, cursor) = scope_row(&tx, generation, scope)?;
        let current = if phase == MmsBackfillPhase::History && descending {
            cursor
        } else {
            checkpoint(&tx, generation, scope, imported)?
        };
        let advances = if phase == MmsBackfillPhase::History && descending {
            crate::history_import::advances_descending_cursor(
                current.as_deref(),
                floor.as_deref(),
                baseline.as_deref().ok_or(Error::Database)?,
                provider_id,
            )?
        } else {
            match current.as_deref() {
                Some(current) => {
                    crate::history_import::canonical_provider_id(provider_id)
                        .ok_or(Error::InvalidRequest("MMS checkpoint"))?
                        > stored_id_number(current)?
                }
                None => true,
            }
        };
        if advances {
            if phase == MmsBackfillPhase::History && descending {
                tx.execute("UPDATE mms_backfill_scopes SET history_cursor=? WHERE source_generation=? AND subscription_id=?", params![provider_id, generation, scope])?;
            } else {
                tx.execute(
                "INSERT INTO mms_scan_checkpoints(source_generation,subscription_id,imported,provider_message_id) VALUES(?,?,?,?) ON CONFLICT(source_generation,subscription_id,imported) DO UPDATE SET provider_message_id=excluded.provider_message_id",
                params![generation, scope, imported, provider_id],
            )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Records page exhaustion. History only completes after every actionable pending acquisition
    /// in the scope drains; blocked and unavailable rows are terminal bookkeeping.
    pub fn finish_mms_backfill_phase(
        &self,
        generation: &str,
        scope: &str,
        phase: MmsBackfillPhase,
        bound: &str,
        exhausted: bool,
    ) -> Result<bool, Error> {
        validate_scope(generation, scope)?;
        validate_id(bound, "MMS scan bound")?;
        if !exhausted {
            return Ok(false);
        }
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if matches!(
            phase,
            MmsBackfillPhase::ProviderRescan | MmsBackfillPhase::LiveGap
        ) {
            tx.commit()?;
            return Err(Error::InvalidRequest("MMS provider rescan checkpoint"));
        }
        if phase != MmsBackfillPhase::History {
            tx.commit()?;
            return Ok(false);
        }
        let (baseline, _, _, _, _, _, _) = scope_row(&tx, generation, scope)?;
        let baseline = baseline.as_deref().ok_or(Error::Database)?;
        if crate::history_import::stored_provider_id(baseline)?
            != crate::history_import::canonical_provider_id(bound)
                .ok_or(Error::InvalidRequest("MMS scan bound"))?
            || pending_acquisitions(&tx, generation, scope)?
        {
            tx.commit()?;
            return Ok(false);
        }
        tx.execute(
            "UPDATE mms_backfill_scopes SET history_complete=1 WHERE source_generation=? AND subscription_id=?",
            params![generation, scope],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Moves a bounded cursor around pending work before returning requests, so a persistent head
    /// failure cannot monopolize repeated passes or create more acquisition rows.
    pub fn mms_backfill_recheck_requests(
        &self,
        generation: &str,
        scope: &str,
    ) -> Result<MmsBackfillRecheck, Error> {
        validate_scope(generation, scope)?;
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (_, _, _, legacy_cursor, _, _, _) = scope_row(&tx, generation, scope)?;
        // Values stored before migration normalization may still carry a sign or padding; they
        // keep their position instead of restarting from zero.
        let legacy_cursor = legacy_cursor
            .as_deref()
            .map(crate::history_import::stored_local_order)
            .transpose()?
            .unwrap_or_default();
        let (pending_cursor, completed_cursor) =
            recheck_cursors(&tx, generation, scope, legacy_cursor)?;
        let pending_budget = MAX_MMS_BACKFILL_RECHECK / 2;
        let (mut requests, pending_next) = recheck_partition(
            &tx,
            generation,
            scope,
            "state='pending'",
            pending_cursor,
            pending_budget,
        )?;
        let (completed, completed_next) = recheck_partition(
            &tx,
            generation,
            scope,
            "state='complete'",
            completed_cursor,
            MAX_MMS_BACKFILL_RECHECK - requests.len(),
        )?;
        requests.extend(completed);
        let next = pending_next.or(completed_next);
        store_recheck_cursors(
            &tx,
            generation,
            scope,
            pending_next.unwrap_or(0),
            completed_next.unwrap_or(0),
        )?;
        tx.execute(
            "UPDATE mms_backfill_scopes SET pending_recheck_cursor=? WHERE source_generation=? AND subscription_id=?",
            params![next.map(|value| value.to_string()), generation, scope],
        )?;
        tx.commit()?;
        let continuation_due = !requests.is_empty();
        Ok(MmsBackfillRecheck {
            requests: requests
                .into_iter()
                .map(
                    |(acquisition_id, _, provider_message_id, direction, state)| {
                        MmsBackfillRecheckRequest {
                            acquisition_id,
                            provider_message_id,
                            direction,
                            state,
                        }
                    },
                )
                .collect(),
            cursor: next.map(|value| value.to_string()),
            budget: MAX_MMS_BACKFILL_RECHECK,
            continuation_due,
        })
    }

    /// Returns due pending work plus a charging-only (or explicit-refresh), newest-first sweep.
    /// Unlike the compatibility method above, unchanged failures are durably delayed and completed
    /// maintenance rests for 24 hours after an exhausted pass.
    pub fn mms_backfill_due_rechecks(
        &self,
        generation: &str,
        scope: &str,
        now_ms: i64,
        conditions: MmsBackfillRecheckConditions,
    ) -> Result<MmsBackfillRecheck, Error> {
        validate_scope(generation, scope)?;
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Measured capacity, not the stored pause: a local pause may mask the ceiling.
        let exclude_imported = recovery_capacity(&tx)? == RecoveryCapacity::Absolute;
        if conditions.capacity_changed || conditions.explicit_refresh {
            clear_recheck_due(&tx, generation, scope)?;
        }
        if conditions.provider_changed {
            reset_pending_recheck_due(
                &tx,
                generation,
                scope,
                MAX_MMS_BACKFILL_RECHECK,
                exclude_imported,
            )?;
        }
        let pending = due_recheck_partition(
            &tx,
            generation,
            scope,
            now_ms,
            MAX_MMS_BACKFILL_RECHECK,
            exclude_imported,
        )?;
        let mut requests = pending;
        if (conditions.charging || conditions.explicit_refresh)
            && requests.len() < MAX_MMS_BACKFILL_RECHECK
        {
            requests.extend(completed_recheck_partition(
                &tx,
                generation,
                scope,
                now_ms,
                conditions.explicit_refresh,
                MAX_MMS_BACKFILL_RECHECK - requests.len(),
                exclude_imported,
            )?);
        }
        let continuation_due = !requests.is_empty();
        tx.commit()?;
        Ok(MmsBackfillRecheck {
            requests: requests
                .into_iter()
                .map(
                    |(acquisition_id, _, provider_message_id, direction, state)| {
                        MmsBackfillRecheckRequest {
                            acquisition_id,
                            provider_message_id,
                            direction,
                            state,
                        }
                    },
                )
                .collect(),
            cursor: None,
            budget: MAX_MMS_BACKFILL_RECHECK,
            continuation_due,
        })
    }

    /// Records actual host feedback for a recheck attempt. A provider-content change clears the
    /// delay immediately; unchanged non-actionable results back off durably.
    pub fn record_mms_backfill_recheck_outcome(
        &self,
        acquisition_id: &str,
        now_ms: i64,
        outcome: MmsBackfillRecheckOutcome,
        conditions: MmsBackfillRecheckConditions,
    ) -> Result<(), Error> {
        if acquisition_id.is_empty() || acquisition_id.len() > 256 {
            return Err(Error::InvalidRequest("MMS acquisition"));
        }
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: MmsAcquisitionState = tx
            .query_row(
                "SELECT state FROM mms_acquisitions WHERE acquisition_id=?",
                [acquisition_id],
                |row| {
                    MmsAcquisitionState::parse(&row.get::<_, String>(0)?)
                        .ok_or(rusqlite::Error::InvalidQuery)
                },
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        if outcome == MmsBackfillRecheckOutcome::Verified && state != MmsAcquisitionState::Complete
        {
            return Err(Error::InvalidRequest("MMS completed verification"));
        }
        let reset = conditions.capacity_changed
            || conditions.explicit_refresh
            || matches!(
                outcome,
                MmsBackfillRecheckOutcome::Progress | MmsBackfillRecheckOutcome::ProviderChanged
            );
        if outcome == MmsBackfillRecheckOutcome::Verified {
            // Completed sweep rows may carry stale backoff state from before they were completed.
            // Verification resolves their claim without treating a successful provider reread as a
            // failure or creating a future pending-work deadline.
            tx.execute(
                "DELETE FROM mms_backfill_recheck_state WHERE acquisition_id=?",
                [acquisition_id],
            )?;
        } else {
            let (due, failures, reason) = if reset {
                (0, 0, None)
            } else {
                let previous: i64 = tx
                    .query_row(
                        "SELECT failure_count FROM mms_backfill_recheck_state WHERE acquisition_id=?",
                        [acquisition_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .unwrap_or(0);
                let failures = previous.saturating_add(1).min(8);
                let exponential_due = || {
                    let delay = MMS_RECHECK_BACKOFF_MS
                        .saturating_mul(1_i64 << failures.saturating_sub(1))
                        .min(MMS_RECHECK_MAX_BACKOFF_MS);
                    now_ms.saturating_add(delay)
                };
                let (due, reason) = match outcome {
                    MmsBackfillRecheckOutcome::AwaitingProvider => (
                        if failures <= MMS_AWAITING_PROVIDER_IMMEDIATE_OBSERVATIONS {
                            0
                        } else {
                            now_ms.saturating_add(MMS_AWAITING_PROVIDER_BACKOFF_MS)
                        },
                        "awaiting_provider",
                    ),
                    MmsBackfillRecheckOutcome::UnchangedUnavailable => {
                        (exponential_due(), "unavailable")
                    }
                    MmsBackfillRecheckOutcome::UnchangedPartUnavailable => {
                        (exponential_due(), "part_unavailable")
                    }
                    MmsBackfillRecheckOutcome::TransientFailure => (exponential_due(), "transient"),
                    MmsBackfillRecheckOutcome::Progress
                    | MmsBackfillRecheckOutcome::ProviderChanged => {
                        unreachable!()
                    }
                    MmsBackfillRecheckOutcome::Verified => unreachable!(),
                };
                (due, failures, Some(reason))
            };
            tx.execute(
                "INSERT INTO mms_backfill_recheck_state(acquisition_id,next_due_at_ms,failure_count,last_reason)
                 VALUES(?,?,?,?)
                 ON CONFLICT(acquisition_id) DO UPDATE SET next_due_at_ms=excluded.next_due_at_ms,failure_count=excluded.failure_count,last_reason=excluded.last_reason",
                params![acquisition_id, due, failures, reason],
            )?;
        }
        tx.execute(
            "INSERT INTO mms_backfill_recheck_attempts(acquisition_id,attempted_at_ms) VALUES(?,?)
             ON CONFLICT(acquisition_id) DO UPDATE SET attempted_at_ms=excluded.attempted_at_ms",
            params![acquisition_id, now_ms],
        )?;
        // The attempt is resolved, so its completed-sweep claim no longer blocks the next batch.
        let claimed = claimed_sweep_scopes(&tx, acquisition_id)?;
        tx.execute(
            "DELETE FROM mms_backfill_completed_claims WHERE acquisition_id=?",
            [acquisition_id],
        )?;
        for (generation, scope) in claimed {
            fold_resolved_completed_batch(&tx, &generation, &scope)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Reopens only bounded terminal local work for a user-requested provider recheck. Completed
    /// messages remain immutable and this API does not authorize any carrier action.
    pub fn request_mms_recheck(
        &self,
        generation: &str,
        scope: &str,
        limit: usize,
    ) -> Result<usize, Error> {
        validate_scope(generation, scope)?;
        if limit == 0 || limit > MAX_MMS_BACKFILL_RECHECK {
            return Err(Error::InvalidRequest("MMS recheck limit"));
        }
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mms_acquisitions WHERE state='pending'",
            [],
            |row| row.get(0),
        )?;
        let limit = limit.min(
            MAX_MMS_ACQUISITIONS
                .saturating_sub(usize::try_from(pending_count).map_err(|_| Error::Database)?),
        );
        let changed = tx.execute(
            "UPDATE mms_acquisitions SET state='pending',reason='manual recheck' WHERE acquisition_id IN (
                SELECT acquisition_id FROM mms_acquisitions
                WHERE source_generation=? AND (subscription_id=? OR ?='android-mms-provider')
                  AND state IN ('blocked','unavailable')
                  AND reason IS NOT 'unknown_subscription'
                  AND subscription_id <> 'android-mms-unknown-subscription'
                ORDER BY local_order LIMIT ?
            )",
            params![generation, scope, scope, limit],
        )?;
        clear_recheck_due(&tx, generation, scope)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Records a transient local-capacity diagnostic for additive compatibility. Scan planning
    /// immediately recomputes the effective pause from measured recovery, media, acquisition, and
    /// persisted remote-capacity facts; this marker is not independent pause authority.
    pub fn pause_mms_backfill_for_local_capacity(
        &self,
        generation: &str,
        scope: &str,
    ) -> Result<(), Error> {
        self.set_mms_backfill_pause(generation, scope, Some(MmsBackfillPause::LocalCapacity))
    }

    /// Call only for the server's canonical `vault_quota_exceeded` response.
    pub fn report_mms_backfill_vault_quota_exceeded(
        &self,
        generation: &str,
        scope: &str,
    ) -> Result<(), Error> {
        self.report_mms_backfill_remote_capacity(generation, scope, false)
    }

    /// A successful reserve or refreshed usage result clears a remote-full pause; it never clears
    /// local/recovery pauses whose own measurements are still authoritative.
    pub fn report_mms_backfill_remote_capacity(
        &self,
        generation: &str,
        scope: &str,
        has_capacity: bool,
    ) -> Result<(), Error> {
        validate_scope(generation, scope)?;
        let mut guard = self.lock()?;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let was_full = remote_storage_full(&tx, generation, scope)?;
        tx.execute(
            "INSERT INTO mms_backfill_remote_capacity(source_generation,subscription_id,storage_full) VALUES(?,?,?) ON CONFLICT(source_generation,subscription_id) DO UPDATE SET storage_full=excluded.storage_full",
            params![generation, scope, !has_capacity],
        )?;
        if has_capacity {
            if was_full {
                clear_recheck_due(&tx, generation, scope)?;
            }
            tx.execute(
                "UPDATE mms_backfill_scopes SET pause_reason=NULL WHERE source_generation=? AND subscription_id=? AND pause_reason=?",
                params![generation, scope, PAUSE_REMOTE_STORAGE],
            )?;
        } else {
            tx.execute(
                "UPDATE mms_backfill_scopes SET pause_reason=? WHERE source_generation=? AND subscription_id=? AND (pause_reason IS NULL OR pause_reason=?)",
                params![PAUSE_REMOTE_STORAGE, generation, scope, PAUSE_REMOTE_STORAGE],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn mms_backfill_status(
        &self,
        generation: &str,
        scope: &str,
    ) -> Result<MmsBackfillStatus, Error> {
        validate_scope(generation, scope)?;
        let guard = self.lock()?;
        let row = guard.conn.query_row(
            "SELECT history_upper_bound,history_complete,pause_reason,pending_recheck_cursor FROM mms_backfill_scopes WHERE source_generation=? AND subscription_id=?",
            params![generation, scope],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
        let Some((baseline, complete, pause, cursor)) = row else {
            return Ok(MmsBackfillStatus {
                baseline_initialized: false,
                history_upper_bound: None,
                history_complete: false,
                pause: None,
                pending_count: 0,
                quarantined_count: quarantine_count(&guard.conn, generation, scope)?,
                recheck_cursor: None,
            });
        };
        let pending: i64 = guard.conn.query_row(
            "SELECT COUNT(*) FROM mms_acquisitions WHERE source_generation=? AND (subscription_id=? OR ?='android-mms-provider') AND state='pending'",
            params![generation, scope, scope],
            |row| row.get(0),
        )?;
        Ok(MmsBackfillStatus {
            baseline_initialized: baseline.is_some(),
            history_upper_bound: baseline,
            history_complete: complete,
            pause: MmsBackfillPause::parse(pause)?,
            pending_count: pending.try_into().map_err(|_| Error::Database)?,
            quarantined_count: quarantine_count(&guard.conn, generation, scope)?,
            recheck_cursor: cursor,
        })
    }

    fn set_mms_backfill_pause(
        &self,
        generation: &str,
        scope: &str,
        pause: Option<MmsBackfillPause>,
    ) -> Result<(), Error> {
        validate_scope(generation, scope)?;
        let guard = self.lock()?;
        guard.conn.execute(
            "UPDATE mms_backfill_scopes SET pause_reason=? WHERE source_generation=? AND subscription_id=?",
            params![pause.map(MmsBackfillPause::code), generation, scope],
        )?;
        Ok(())
    }
}

fn ensure_scope(
    conn: &Connection,
    generation: &str,
    scope: &str,
    observed_max_id: &str,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO mms_backfill_scopes(source_generation,subscription_id,migration_done,history_descending) VALUES(?,?,1,1) ON CONFLICT(source_generation,subscription_id) DO NOTHING",
        params![generation, scope],
    )?;
    let missing: bool = conn.query_row(
        "SELECT history_upper_bound IS NULL FROM mms_backfill_scopes WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| row.get(0),
    )?;
    if missing {
        conn.execute("UPDATE mms_backfill_scopes SET history_upper_bound=? WHERE source_generation=? AND subscription_id=?", params![observed_max_id, generation, scope])?;
        ensure_checkpoint(conn, generation, scope, false, observed_max_id)?;
        ensure_checkpoint(conn, generation, scope, true, "")?;
    }
    Ok(())
}

/// Legacy Android stored an acquisition UUID here, while current core stores a local-order cursor.
/// Resolve only a known acquisition in this source generation; an expired/pruned UUID safely starts
/// a new bounded pass instead of blocking migration.
fn resolve_legacy_recheck_cursor(
    conn: &Connection,
    generation: &str,
    cursor: Option<&str>,
) -> Result<Option<String>, Error> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    if let Some(order) = crate::history_import::normalized_local_order(cursor) {
        return Ok(Some(order));
    }
    if crate::history_import::looks_numeric(cursor) {
        return Err(Error::InvalidRequest("MMS recheck cursor"));
    }
    let order = conn
        .query_row(
        "SELECT local_order FROM mms_acquisitions WHERE acquisition_id=? AND source_generation=?",
        params![cursor, generation],
        |row| row.get::<_, i64>(0),
    )
        .optional()?;
    Ok(order.map(|order| order.to_string()))
}

/// A lower observed provider maximum means IDs may have been recycled. Keep the immutable history
/// baseline but rewind the live cursor under the same generation so the recreated range is read.
fn rewind_live_checkpoint_on_regression(
    conn: &Connection,
    generation: &str,
    scope: &str,
    observed_max_id: &str,
) -> Result<(), Error> {
    let Some(live) = checkpoint(conn, generation, scope, false)? else {
        return Ok(());
    };
    let observed = crate::history_import::canonical_provider_id(observed_max_id)
        .ok_or(Error::InvalidRequest("MMS observed maximum"))?;
    if observed < crate::history_import::stored_provider_id(&live)? {
        let checkpoint = live_gap(conn, generation, scope)?
            .map(|gap| {
                let floor = crate::history_import::stored_provider_id(&gap.floor)?;
                Ok::<_, Error>(if observed < floor { observed } else { floor })
            })
            .transpose()?
            .unwrap_or(observed);
        conn.execute(
            "UPDATE mms_scan_checkpoints SET provider_message_id=? WHERE source_generation=? AND subscription_id=? AND imported=0",
            params![checkpoint.to_string(), generation, scope],
        )?;
        conn.execute(
            "DELETE FROM mms_live_gaps WHERE source_generation=? AND subscription_id=?",
            params![generation, scope],
        )?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct MmsLiveGap {
    upper_bound: String,
    floor: String,
    cursor: Option<String>,
    token: String,
}

fn live_gap(conn: &Connection, generation: &str, scope: &str) -> Result<Option<MmsLiveGap>, Error> {
    conn.query_row(
        "SELECT upper_bound,floor,cursor,token FROM mms_live_gaps WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| {
            Ok(MmsLiveGap {
                upper_bound: row.get(0)?,
                floor: row.get(1)?,
                cursor: row.get(2)?,
                token: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn open_live_gap(
    conn: &Connection,
    generation: &str,
    scope: &str,
    observed_max_id: &str,
) -> Result<Option<MmsLiveGap>, Error> {
    if let Some(gap) = live_gap(conn, generation, scope)? {
        return Ok(Some(gap));
    }
    let Some(live) = checkpoint(conn, generation, scope, false)? else {
        return Ok(None);
    };
    let live_id = crate::history_import::stored_provider_id(&live)?;
    let observed = crate::history_import::canonical_provider_id(observed_max_id)
        .ok_or(Error::InvalidRequest("MMS observed maximum"))?;
    if observed.saturating_sub(live_id) <= LIVE_GAP_THRESHOLD_IDS {
        return Ok(None);
    }
    let gap = MmsLiveGap {
        upper_bound: observed_max_id.into(),
        floor: live,
        cursor: None,
        token: uuid::Uuid::new_v4().to_string(),
    };
    conn.execute(
        "INSERT INTO mms_live_gaps(source_generation,subscription_id,upper_bound,floor,cursor,token) VALUES(?,?,?,?,NULL,?)",
        params![generation, scope, gap.upper_bound, gap.floor, gap.token],
    )?;
    conn.execute(
        "UPDATE mms_scan_checkpoints SET provider_message_id=? WHERE source_generation=? AND subscription_id=? AND imported=0",
        params![observed_max_id, generation, scope],
    )?;
    Ok(Some(gap))
}

fn ensure_checkpoint(
    conn: &Connection,
    generation: &str,
    scope: &str,
    imported: bool,
    value: &str,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO mms_scan_checkpoints(source_generation,subscription_id,imported,provider_message_id) VALUES(?,?,?,?) ON CONFLICT(source_generation,subscription_id,imported) DO NOTHING",
        params![generation, scope, imported, value],
    )?;
    Ok(())
}

type ScopeRow = (
    Option<String>,
    bool,
    Option<MmsBackfillPause>,
    Option<String>,
    bool,
    Option<String>,
    Option<String>,
);

fn scope_row(conn: &Connection, generation: &str, scope: &str) -> Result<ScopeRow, Error> {
    let row = conn.query_row(
        "SELECT history_upper_bound,history_complete,pause_reason,pending_recheck_cursor,history_descending,history_floor,history_cursor FROM mms_backfill_scopes WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
    ).optional()?.ok_or(Error::Database)?;
    Ok((
        row.0,
        row.1,
        MmsBackfillPause::parse(row.2)?,
        row.3,
        row.4,
        row.5,
        row.6,
    ))
}

fn checkpoint(
    conn: &Connection,
    generation: &str,
    scope: &str,
    imported: bool,
) -> Result<Option<String>, Error> {
    conn.query_row(
        "SELECT provider_message_id FROM mms_scan_checkpoints WHERE source_generation=? AND subscription_id=? AND imported=?",
        params![generation, scope, imported],
        |row| row.get::<_, String>(0),
    ).optional().map(|value| value.filter(|value| !value.is_empty())).map_err(Into::into)
}

fn provider_rescan(
    conn: &Connection,
    generation: &str,
    scope: &str,
) -> Result<Option<(String, Option<String>, String)>, Error> {
    conn.query_row(
        "SELECT upper_bound,cursor,token FROM mms_backfill_provider_rescans WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(Into::into)
}

fn refresh_local_pause(
    conn: &Connection,
    generation: &str,
    scope: &str,
    pending_bytes: u64,
    previous_pause: Option<MmsBackfillPause>,
) -> Result<Option<MmsBackfillPause>, Error> {
    let recovery = recovery_capacity(conn)?;
    let local_full = pending_bytes >= MAX_PENDING_MMS_MEDIA_BYTES
        || crate::mms::pending_acquisition_capacity_reached(conn)?;
    let remote_full = remote_storage_full(conn, generation, scope)?;
    let pause = effective_pause(recovery, local_full, remote_full);
    if matches!(
        previous_pause,
        Some(MmsBackfillPause::LocalCapacity | MmsBackfillPause::AbsoluteRecoveryCapacity)
    ) && !matches!(
        pause,
        Some(MmsBackfillPause::LocalCapacity | MmsBackfillPause::AbsoluteRecoveryCapacity)
    ) {
        clear_recheck_due(conn, generation, scope)?;
    }
    conn.execute(
        "UPDATE mms_backfill_scopes SET pause_reason=? WHERE source_generation=? AND subscription_id=?",
        params![pause.map(MmsBackfillPause::code), generation, scope],
    )?;
    Ok(pause)
}

fn effective_pause(
    recovery: RecoveryCapacity,
    local_full: bool,
    remote_full: bool,
) -> Option<MmsBackfillPause> {
    if local_full {
        Some(MmsBackfillPause::LocalCapacity)
    } else if recovery == RecoveryCapacity::Absolute {
        Some(MmsBackfillPause::AbsoluteRecoveryCapacity)
    } else if recovery == RecoveryCapacity::Reserve {
        Some(MmsBackfillPause::RecoveryCapacity)
    } else if remote_full {
        Some(MmsBackfillPause::RemoteStorage)
    } else {
        None
    }
}

/// New imported rows must not consume the history recovery reserve after a page was planned.
/// Live rows intentionally retain their existing admission behavior at Reserve capacity.
pub(crate) fn imported_mms_acquisition_capacity_available(
    conn: &Connection,
) -> Result<bool, Error> {
    Ok(recovery_capacity(conn)? == RecoveryCapacity::Available)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryCapacity {
    Available,
    Reserve,
    Absolute,
}

fn remote_storage_full(conn: &Connection, generation: &str, scope: &str) -> Result<bool, Error> {
    conn.query_row(
        "SELECT storage_full FROM mms_backfill_remote_capacity WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| row.get(0),
    )
    .optional()
    .map(|value| value.unwrap_or(false))
    .map_err(Into::into)
}

fn pending_acquisitions(conn: &Connection, generation: &str, scope: &str) -> Result<bool, Error> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM mms_acquisitions WHERE source_generation=? AND (subscription_id=? OR ?='android-mms-provider') AND state='pending')", params![generation, scope, scope], |row| row.get(0)).map_err(Into::into)
}

fn quarantine_count(conn: &Connection, generation: &str, scope: &str) -> Result<u64, Error> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM mms_provider_identity_quarantines WHERE source_generation=? AND (subscription_id=? OR ?='android-mms-provider')",
        params![generation, scope, scope],
        |row| row.get(0),
    )?;
    count.try_into().map_err(|_| Error::Database)
}

fn recheck_cursors(
    conn: &Connection,
    generation: &str,
    scope: &str,
    legacy_cursor: i64,
) -> Result<(i64, i64), Error> {
    conn.query_row(
        "SELECT pending_cursor,completed_cursor FROM mms_backfill_recheck_cursors WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .map_or(Ok((legacy_cursor, 0)), Ok)
}

fn store_recheck_cursors(
    conn: &Connection,
    generation: &str,
    scope: &str,
    pending: i64,
    completed: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO mms_backfill_recheck_cursors(source_generation,subscription_id,pending_cursor,completed_cursor) VALUES(?,?,?,?) ON CONFLICT(source_generation,subscription_id) DO UPDATE SET pending_cursor=excluded.pending_cursor,completed_cursor=excluded.completed_cursor",
        params![generation, scope, pending, completed],
    )?;
    Ok(())
}

type RecheckRow = (String, i64, String, Direction, MmsAcquisitionState);

fn legacy_id(value: &str, name: &'static str) -> Result<String, Error> {
    crate::history_import::normalized_provider_id(value).ok_or(Error::InvalidRequest(name))
}

fn normalize_stored_history_state(
    conn: &Connection,
    generation: &str,
    scope: &str,
) -> Result<(), Error> {
    let state: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT history_upper_bound,history_floor,history_cursor FROM mms_backfill_scopes WHERE source_generation=? AND subscription_id=?",
            params![generation, scope],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((upper, floor, cursor)) = state {
        let normalize = |value: Option<String>| -> Result<Option<String>, Error> {
            value
                .map(|value| {
                    crate::history_import::normalized_provider_id(&value).ok_or(Error::Database)
                })
                .transpose()
        };
        conn.execute(
            "UPDATE mms_backfill_scopes SET history_upper_bound=?,history_floor=?,history_cursor=? WHERE source_generation=? AND subscription_id=?",
            params![normalize(upper)?, normalize(floor)?, normalize(cursor)?, generation, scope],
        )?;
    }

    let mut statement = conn.prepare(
        "SELECT imported,provider_message_id FROM mms_scan_checkpoints WHERE source_generation=? AND subscription_id=?",
    )?;
    let checkpoints = statement
        .query_map(params![generation, scope], |row| {
            Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(statement);
    for (imported, value) in checkpoints {
        if value.is_empty() {
            continue;
        }
        let normalized =
            crate::history_import::normalized_provider_id(&value).ok_or(Error::Database)?;
        conn.execute(
            "UPDATE mms_scan_checkpoints SET provider_message_id=? WHERE source_generation=? AND subscription_id=? AND imported=?",
            params![normalized, generation, scope, imported],
        )?;
    }
    Ok(())
}

fn recheck_partition(
    conn: &Connection,
    generation: &str,
    scope: &str,
    state_predicate: &str,
    cursor: i64,
    limit: usize,
) -> Result<(Vec<RecheckRow>, Option<i64>), Error> {
    if limit == 0 {
        return Ok((Vec::new(), Some(cursor)));
    }
    let query = format!(
        "SELECT acquisition_id,local_order,provider_message_id,direction,state FROM mms_acquisitions WHERE source_generation=? AND (subscription_id=? OR ?='android-mms-provider') AND {state_predicate} AND local_order>? ORDER BY local_order LIMIT ?"
    );
    let mut statement = conn.prepare(&query)?;
    let mut rows = statement
        .query_map(
            params![generation, scope, scope, cursor, limit],
            decode_recheck_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.is_empty() && cursor != 0 {
        rows = statement
            .query_map(
                params![generation, scope, scope, 0, limit],
                decode_recheck_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
    }
    let next = rows.last().map(|row| row.1);
    Ok((rows, next))
}

fn clear_recheck_due(conn: &Connection, generation: &str, scope: &str) -> Result<(), Error> {
    conn.execute(
        "UPDATE mms_backfill_recheck_state SET next_due_at_ms=0,failure_count=0,last_reason=NULL
         WHERE acquisition_id IN (
           SELECT acquisition_id FROM mms_acquisitions
            WHERE source_generation=? AND (subscription_id=? OR ?='android-mms-provider') AND state='pending'
         )",
        params![generation, scope, scope],
    )?;
    Ok(())
}

/// Pending rows of one scope in numeric provider chronology, newest first. The provider hint reset
/// and the fair due selection both start from this bounded candidate set.
fn newest_pending_candidates(provider_wide: bool, provenance: &str, limit_sql: &str) -> String {
    let scope_predicate = if provider_wide {
        ""
    } else {
        "AND subscription_id=?"
    };
    format!(
        "SELECT acquisition_id,local_order,provider_message_id,direction,state FROM mms_acquisitions
         WHERE source_generation=? {scope_predicate} AND state='pending' {provenance}
         ORDER BY length(provider_message_id) DESC,provider_message_id DESC,local_order DESC
         LIMIT {limit_sql}"
    )
}

/// At the snapshot ceiling only live rows take part in recheck selection, so imported history
/// keeps its attempt and claim bookkeeping until capacity returns. Provenance is the stored
/// acquisition input, and rows with missing provenance are excluded.
fn live_provenance_filter(exclude_imported: bool, input_column: &str) -> String {
    if exclude_imported {
        format!("AND json_extract({input_column},'$.imported')=0")
    } else {
        String::new()
    }
}

/// Binds the scope placeholders used by `newest_pending_candidates`, in order.
fn scope_values(generation: &str, scope: &str, provider_wide: bool) -> Vec<Value> {
    let mut values = vec![Value::Text(generation.into())];
    if !provider_wide {
        values.push(Value::Text(scope.into()));
    }
    values
}

fn reset_pending_recheck_due(
    conn: &Connection,
    generation: &str,
    scope: &str,
    limit: usize,
    exclude_imported: bool,
) -> Result<(), Error> {
    let provider_wide = scope == PROVIDER_WIDE_SCOPE;
    // The awaiting_provider clause only adds failure_count==2 rows (lower counts already match the
    // failure_count clause); for those rows the hint clears next_due_at_ms and attempted_at_ms.
    let selected = format!(
        "SELECT c.acquisition_id FROM ({}) c
         LEFT JOIN mms_backfill_recheck_state r ON r.acquisition_id=c.acquisition_id
         WHERE r.acquisition_id IS NULL
            OR r.failure_count<?
            OR (r.last_reason='awaiting_provider' AND r.failure_count<=?)",
        newest_pending_candidates(
            provider_wide,
            &live_provenance_filter(exclude_imported, "input"),
            "?"
        )
    );
    let mut values = scope_values(generation, scope, provider_wide);
    values.push(Value::Integer(limit as i64));
    values.extend([
        Value::Integer(MMS_PROVIDER_CHANGE_RESET_MAX_FAILURES),
        Value::Integer(MMS_AWAITING_PROVIDER_IMMEDIATE_OBSERVATIONS),
    ]);
    conn.execute(
        &format!(
            "UPDATE mms_backfill_recheck_state SET next_due_at_ms=0
             WHERE acquisition_id IN ({selected})"
        ),
        params_from_iter(values.iter()),
    )?;
    // The same newest rows also lose their attempt stamp, so a fresh provider change outranks older
    // never-ready rows in the fair due order.
    conn.execute(
        &format!(
            "UPDATE mms_backfill_recheck_attempts SET attempted_at_ms=0
             WHERE acquisition_id IN ({selected})"
        ),
        params_from_iter(values.iter()),
    )?;
    Ok(())
}

/// Due pending work, fairly ordered: least recently attempted first (never attempted is 0), then
/// newest numeric provider chronology, then newest local order. Only the capped pending partition
/// participates; include legacy over-cap rows too so they can drain instead of starving forever.
fn due_recheck_partition(
    conn: &Connection,
    generation: &str,
    scope: &str,
    now_ms: i64,
    limit: usize,
    exclude_imported: bool,
) -> Result<Vec<RecheckRow>, Error> {
    let provider_wide = scope == PROVIDER_WIDE_SCOPE;
    let query = format!(
        "SELECT c.acquisition_id,c.local_order,c.provider_message_id,c.direction,c.state FROM mms_acquisitions c
          LEFT JOIN mms_backfill_recheck_state r ON r.acquisition_id=c.acquisition_id
          LEFT JOIN mms_backfill_recheck_attempts t ON t.acquisition_id=c.acquisition_id
          WHERE c.source_generation=? {scope_predicate} AND c.state='pending' {provenance} AND (COALESCE(r.next_due_at_ms,0)<=? OR ?<t.attempted_at_ms)
          ORDER BY COALESCE(t.attempted_at_ms,0) ASC,length(c.provider_message_id) DESC,c.provider_message_id DESC,c.local_order DESC
          LIMIT ?",
        scope_predicate = if provider_wide { "" } else { "AND c.subscription_id=?" },
        provenance = live_provenance_filter(exclude_imported, "c.input"),
    );
    let mut statement = conn.prepare(&query)?;
    let mut values = scope_values(generation, scope, provider_wide);
    values.extend([
        Value::Integer(now_ms),
        Value::Integer(now_ms),
        Value::Integer(limit as i64),
    ]);
    statement
        .query_map(params_from_iter(values.iter()), decode_recheck_row)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

const PROVIDER_WIDE_SCOPE: &str = "android-mms-provider";
const COMPLETED_SWEEP_ORDER: &str =
    "length(provider_message_id) DESC,provider_message_id DESC,local_order DESC";
// The keyset cursor is split into disjoint index ranges (same provider ID and earlier local order,
// same length and smaller provider ID, shorter length). Each range is one seek on the expression
// index, so already-swept history is never rescanned.
const SEGMENT_CURSOR_ROW: &str =
    "AND length(provider_message_id)=? AND provider_message_id=? AND local_order<?";
const SEGMENT_CURSOR_LENGTH: &str = "AND length(provider_message_id)=? AND provider_message_id<?";
const SEGMENT_SHORTER: &str = "AND length(provider_message_id)<?";
const SEGMENT_ALL: &str = "";
const ORDER_SAME_PROVIDER_ID: &str = "local_order DESC";
const ORDER_SAME_LENGTH: &str = "provider_message_id DESC,local_order DESC";

/// Numeric provider chronology plus local order: the durable completed-sweep position.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SweepPosition {
    length: i64,
    provider: String,
    order: i64,
}

impl SweepPosition {
    fn of(row: &RecheckRow) -> Self {
        Self {
            length: i64::try_from(row.2.chars().count()).unwrap_or(i64::MAX),
            provider: row.2.clone(),
            order: row.1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompletedSweep {
    started_at_ms: i64,
    completed_at_ms: Option<i64>,
    cursor: Option<SweepPosition>,
    /// End of the batch whose claims are still unresolved. It becomes the cursor only then.
    batch_end: Option<SweepPosition>,
}

impl CompletedSweep {
    fn restart(&mut self, now_ms: i64) {
        self.started_at_ms = now_ms;
        self.completed_at_ms = None;
        self.cursor = None;
    }

    fn advance_past_resolved_batch(&mut self) {
        if let Some(end) = self.batch_end.take() {
            self.cursor = Some(end);
        }
    }
}

fn sweep_position(
    length: Option<i64>,
    provider: Option<String>,
    order: Option<i64>,
) -> Option<SweepPosition> {
    Some(SweepPosition {
        length: length?,
        provider: provider?,
        order: order?,
    })
}

fn load_completed_sweep(
    conn: &Connection,
    generation: &str,
    scope: &str,
) -> Result<Option<CompletedSweep>, Error> {
    conn.query_row(
        "SELECT started_at_ms,completed_at_ms,cursor_len,cursor_provider,cursor_order,batch_len,batch_provider,batch_order
         FROM mms_backfill_completed_sweeps WHERE source_generation=? AND subscription_id=?",
        params![generation, scope],
        |row| {
            Ok(CompletedSweep {
                started_at_ms: row.get(0)?,
                completed_at_ms: row.get(1)?,
                cursor: sweep_position(row.get(2)?, row.get(3)?, row.get(4)?),
                batch_end: sweep_position(row.get(5)?, row.get(6)?, row.get(7)?),
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn store_completed_sweep(
    conn: &Connection,
    generation: &str,
    scope: &str,
    sweep: &CompletedSweep,
) -> Result<(), Error> {
    let cursor = sweep.cursor.as_ref();
    let batch = sweep.batch_end.as_ref();
    conn.execute(
        "INSERT INTO mms_backfill_completed_sweeps(source_generation,subscription_id,started_at_ms,completed_at_ms,cursor_len,cursor_provider,cursor_order,batch_len,batch_provider,batch_order)
         VALUES(?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(source_generation,subscription_id) DO UPDATE SET started_at_ms=excluded.started_at_ms,completed_at_ms=excluded.completed_at_ms,cursor_len=excluded.cursor_len,cursor_provider=excluded.cursor_provider,cursor_order=excluded.cursor_order,batch_len=excluded.batch_len,batch_provider=excluded.batch_provider,batch_order=excluded.batch_order",
        params![
            generation,
            scope,
            sweep.started_at_ms,
            sweep.completed_at_ms,
            cursor.map(|position| position.length),
            cursor.map(|position| position.provider.clone()),
            cursor.map(|position| position.order),
            batch.map(|position| position.length),
            batch.map(|position| position.provider.clone()),
            batch.map(|position| position.order),
        ],
    )?;
    Ok(())
}

/// Scopes whose sweep claimed this acquisition, read before the claim is removed.
fn claimed_sweep_scopes(
    conn: &Connection,
    acquisition_id: &str,
) -> Result<Vec<(String, String)>, Error> {
    let mut statement = conn.prepare(
        "SELECT source_generation,subscription_id FROM mms_backfill_completed_claims WHERE acquisition_id=?",
    )?;
    statement
        .query_map([acquisition_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

/// Moves the cursor to a claimed batch's end once none of its claims remain.
fn fold_resolved_completed_batch(
    conn: &Connection,
    generation: &str,
    scope: &str,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE mms_backfill_completed_sweeps
         SET cursor_len=batch_len,cursor_provider=batch_provider,cursor_order=batch_order,batch_len=NULL,batch_provider=NULL,batch_order=NULL
         WHERE source_generation=? AND subscription_id=? AND batch_provider IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM mms_backfill_completed_claims WHERE source_generation=? AND subscription_id=?)",
        params![generation, scope, generation, scope],
    )?;
    Ok(())
}

/// Returns unresolved claims first, so an interrupted or budget-limited batch is never discarded.
fn claimed_completed_rows(
    conn: &Connection,
    generation: &str,
    scope: &str,
    limit: usize,
    exclude_imported: bool,
) -> Result<Vec<RecheckRow>, Error> {
    conn.execute(
        "DELETE FROM mms_backfill_completed_claims WHERE source_generation=? AND subscription_id=?
           AND NOT EXISTS(SELECT 1 FROM mms_acquisitions a WHERE a.acquisition_id=mms_backfill_completed_claims.acquisition_id)",
        params![generation, scope],
    )?;
    let mut statement = conn.prepare(&format!(
        "SELECT a.acquisition_id,a.local_order,a.provider_message_id,a.direction,a.state
         FROM mms_backfill_completed_claims c JOIN mms_acquisitions a ON a.acquisition_id=c.acquisition_id
         WHERE c.source_generation=? AND c.subscription_id=? {provenance}
         ORDER BY length(a.provider_message_id) DESC,a.provider_message_id DESC,a.local_order DESC LIMIT ?",
        provenance = live_provenance_filter(exclude_imported, "a.input"),
    ))?;
    statement
        .query_map(params![generation, scope, limit], decode_recheck_row)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

fn claim_completed_rows(
    conn: &Connection,
    generation: &str,
    scope: &str,
    rows: &[RecheckRow],
) -> Result<(), Error> {
    let mut statement = conn.prepare(
        "INSERT OR IGNORE INTO mms_backfill_completed_claims(source_generation,subscription_id,acquisition_id) VALUES(?,?,?)",
    )?;
    for row in rows {
        statement.execute(params![generation, scope, row.0])?;
    }
    Ok(())
}

fn completed_segment_sql(provider_wide: bool, filter: &str, order: &str) -> String {
    let scope = if provider_wide {
        ""
    } else {
        " AND subscription_id=?"
    };
    format!(
        "SELECT acquisition_id,local_order,provider_message_id,direction,state FROM mms_acquisitions
         WHERE source_generation=?{scope} AND state='complete' {filter}
         ORDER BY {order} LIMIT ?"
    )
}

/// The exact-scope and provider-wide queries are separate statements so neither uses an OR that
/// would prevent a single ordered index walk.
/// Keyset statements for one batch: each is a disjoint ordered index range, and the caller appends
/// the remaining limit as its last parameter.
fn completed_segments(
    generation: &str,
    scope: &str,
    cursor: Option<&SweepPosition>,
    exclude_imported: bool,
) -> Vec<(String, Vec<Value>)> {
    let provider_wide = scope == PROVIDER_WIDE_SCOPE;
    let filters: Vec<(&str, &str, Vec<Value>)> = match cursor {
        None => vec![(SEGMENT_ALL, COMPLETED_SWEEP_ORDER, Vec::new())],
        Some(position) => vec![
            (
                SEGMENT_CURSOR_ROW,
                // Equal length and provider ID are constant here, so only the local order remains.
                ORDER_SAME_PROVIDER_ID,
                vec![
                    Value::Integer(position.length),
                    Value::Text(position.provider.clone()),
                    Value::Integer(position.order),
                ],
            ),
            (
                SEGMENT_CURSOR_LENGTH,
                ORDER_SAME_LENGTH,
                vec![
                    Value::Integer(position.length),
                    Value::Text(position.provider.clone()),
                ],
            ),
            (
                SEGMENT_SHORTER,
                COMPLETED_SWEEP_ORDER,
                vec![Value::Integer(position.length)],
            ),
        ],
    };
    filters
        .into_iter()
        .map(|(filter, order, filter_values)| {
            let mut values = vec![Value::Text(generation.into())];
            if !provider_wide {
                values.push(Value::Text(scope.into()));
            }
            values.extend(filter_values);
            let filter = format!(
                "{filter} {}",
                live_provenance_filter(exclude_imported, "input")
            );
            (completed_segment_sql(provider_wide, &filter, order), values)
        })
        .collect()
}

fn completed_batch_rows(
    conn: &Connection,
    generation: &str,
    scope: &str,
    cursor: Option<&SweepPosition>,
    limit: usize,
    exclude_imported: bool,
) -> Result<Vec<RecheckRow>, Error> {
    let mut rows = Vec::new();
    for (sql, mut values) in completed_segments(generation, scope, cursor, exclude_imported) {
        let remaining = limit.saturating_sub(rows.len());
        if remaining == 0 {
            break;
        }
        values.push(Value::Integer(
            i64::try_from(remaining).map_err(|_| Error::Database)?,
        ));
        let mut statement = conn.prepare(&sql)?;
        rows.extend(
            statement
                .query_map(params_from_iter(values), decode_recheck_row)?
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    Ok(rows)
}

/// Completed maintenance is a persisted, newest-first sweep. Claimed rows from an unresolved batch
/// return first. A new batch claims rows without moving the cursor; the cursor moves only after its
/// outcomes are recorded. The 24-hour rest starts once a sweep finds no rows after its cursor.
/// Only an explicit refresh may interrupt a resting sweep, and it starts one bounded round.
fn completed_recheck_partition(
    conn: &Connection,
    generation: &str,
    scope: &str,
    now_ms: i64,
    explicit_refresh: bool,
    limit: usize,
    exclude_imported: bool,
) -> Result<Vec<RecheckRow>, Error> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let claimed = claimed_completed_rows(conn, generation, scope, limit, exclude_imported)?;
    if !claimed.is_empty() {
        return Ok(claimed);
    }
    let mut sweep = load_completed_sweep(conn, generation, scope)?.unwrap_or(CompletedSweep {
        started_at_ms: now_ms,
        completed_at_ms: None,
        cursor: None,
        batch_end: None,
    });
    if sweep.started_at_ms > now_ms || sweep.completed_at_ms.is_some_and(|done| done > now_ms) {
        // A rolled-back clock must not freeze maintenance behind a future rest or start time.
        sweep.restart(now_ms);
    }
    sweep.advance_past_resolved_batch();
    let resting = sweep
        .completed_at_ms
        .is_some_and(|done| done.saturating_add(MMS_COMPLETED_RECHECK_REST_MS) > now_ms);
    let rows = if resting && !explicit_refresh {
        Vec::new()
    } else {
        if sweep.completed_at_ms.is_some() {
            sweep.restart(now_ms);
        }
        let rows = completed_batch_rows(
            conn,
            generation,
            scope,
            sweep.cursor.as_ref(),
            limit,
            exclude_imported,
        )?;
        match rows.last() {
            Some(last) => {
                claim_completed_rows(conn, generation, scope, &rows)?;
                sweep.batch_end = Some(SweepPosition::of(last));
            }
            None => {
                sweep.completed_at_ms = Some(now_ms);
                sweep.cursor = None;
            }
        }
        rows
    };
    store_completed_sweep(conn, generation, scope, &sweep)?;
    Ok(rows)
}

fn decode_recheck_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RecheckRow> {
    let direction = match row.get::<_, String>(3)?.as_str() {
        "incoming" => Direction::Incoming,
        "outgoing" => Direction::Outgoing,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let state = MmsAcquisitionState::parse(&row.get::<_, String>(4)?)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, direction, state))
}

pub(crate) fn record_provider_identity_quarantine(
    conn: &Connection,
    input: &MmsAcquisitionInput,
    reason: &str,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO mms_provider_identity_quarantines(source_generation,subscription_id,provider_message_id,direction,evidence_json,recorded_at_ms) VALUES(?,?,?,?,?,?) ON CONFLICT(source_generation,subscription_id,provider_message_id,direction) DO UPDATE SET evidence_json=excluded.evidence_json,recorded_at_ms=excluded.recorded_at_ms",
        params![
            input.source.source_generation,
            input.source.subscription_id,
            input.source.provider_message_id,
            crate::mms::direction_code(input.direction),
            super::json(&serde_json::json!({"reason": reason, "input": input}))?,
            crate::notifications::now_ms(),
        ],
    )?;
    conn.execute(
        "DELETE FROM mms_provider_identity_quarantines WHERE rowid IN (
            SELECT rowid FROM mms_provider_identity_quarantines
            ORDER BY recorded_at_ms DESC, rowid DESC LIMIT -1 OFFSET ?
        )",
        params![MAX_MMS_ACQUISITIONS as i64],
    )?;
    Ok(())
}

fn recovery_capacity(conn: &Connection) -> Result<RecoveryCapacity, Error> {
    let records: i64 = conn.query_row(
        "SELECT COALESCE(MAX(local_order),0) FROM messages",
        [],
        |row| row.get(0),
    )?;
    let pages = pragma_integer(conn, "PRAGMA page_count")?;
    let page_size = pragma_integer(conn, "PRAGMA page_size")?;
    let records: u64 = records.try_into().map_err(|_| Error::Database)?;
    let transport_records = known_transport_record_count(conn)?;
    let bytes: u64 = pages
        .saturating_mul(page_size)
        .try_into()
        .map_err(|_| Error::Database)?;
    let capacity = classify_recovery_capacity(records, transport_records, bytes);
    if capacity == RecoveryCapacity::Reserve && get_meta(conn, SNAPSHOT_HIGH_WATER_META)?.is_none()
    {
        // Older/unreachable servers have not supplied a retained-record inventory. Preserve the
        // prior admission reserve until the existing authenticated probe establishes that budget.
        return Ok(RecoveryCapacity::Absolute);
    }
    Ok(capacity)
}

fn classify_recovery_capacity(
    records: u64,
    transport_records: u64,
    bytes: u64,
) -> RecoveryCapacity {
    // Database pages include indexes, old outbox copies and superseded journal records. They are
    // an import-reserve warning, not proof that the retained server snapshot hit its byte limit.
    if records.max(transport_records)
        >= RECOVERY_RECORD_BUDGET.saturating_sub(LIVE_SNAPSHOT_RECORD_HEADROOM)
    {
        RecoveryCapacity::Absolute
    } else if records >= RECOVERY_RECORD_BUDGET - RECOVERY_RECORD_RESERVE
        || bytes >= MAX_SNAPSHOT_BYTES - RECOVERY_BYTE_RESERVE
    {
        RecoveryCapacity::Reserve
    } else {
        RecoveryCapacity::Available
    }
}

/// Only a trusted server cut describes retained records. Add indexed post-cut journal work and
/// unpublished local work; never count lifetime notifications that the server already compacted.
fn known_transport_record_count(conn: &Connection) -> Result<u64, Error> {
    let Some(high) = get_meta(conn, SNAPSHOT_HIGH_WATER_META)? else {
        return Ok(0);
    };
    let high: i64 = high.parse().map_err(|_| Error::Database)?;
    let count: u64 = get_meta(conn, SNAPSHOT_COUNT_META)?
        .ok_or(Error::Database)?
        .parse()
        .map_err(|_| Error::Database)?;
    let tail: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM journal WHERE cursor>? LIMIT ?)",
        params![high, RECOVERY_RECORD_BUDGET],
        |r| r.get(0),
    )?;
    let pending:i64=conn.query_row("SELECT COUNT(*) FROM (SELECT 1 FROM outbox WHERE state='unsealed' UNION ALL SELECT 1 FROM outbox WHERE state='queued' LIMIT ?)",[RECOVERY_RECORD_BUDGET],|r|r.get(0))?;
    let acknowledgements: u64 = get_meta(conn, SNAPSHOT_ACKS_META)?
        .unwrap_or_else(|| "0".into())
        .parse()
        .map_err(|_| Error::Database)?;
    Ok(count
        .saturating_add(tail as u64)
        .saturating_add(pending as u64)
        .saturating_add(acknowledgements))
}

pub(crate) fn record_snapshot_capacity(
    conn: &Connection,
    high: u64,
    count: u64,
) -> Result<(), Error> {
    let old = get_meta(conn, SNAPSHOT_HIGH_WATER_META)?.and_then(|v| v.parse::<u64>().ok());
    if old.is_some_and(|old| old > high) {
        return Ok(());
    }
    for (key, value) in [
        (SNAPSHOT_HIGH_WATER_META, high.to_string()),
        (SNAPSHOT_COUNT_META, count.to_string()),
        (SNAPSHOT_ACKS_META, "0".into()),
    ] {
        conn.execute("INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v WHERE metadata.v!=excluded.v",params![key,value])?;
    }
    Ok(())
}

pub(crate) fn record_recovery_ack(conn: &Connection) -> Result<(), Error> {
    let count: u64 = get_meta(conn, SNAPSHOT_ACKS_META)?
        .unwrap_or_else(|| "0".into())
        .parse()
        .map_err(|_| Error::Database)?;
    set_meta(
        conn,
        SNAPSHOT_ACKS_META,
        &count.saturating_add(1).to_string(),
    )
}

/// SQLCipher can report integer pragmas as text.
pub(crate) fn pragma_integer(conn: &Connection, pragma: &str) -> Result<i64, Error> {
    match conn.query_row(pragma, [], |row| row.get::<_, rusqlite::types::Value>(0))? {
        rusqlite::types::Value::Integer(value) => Ok(value),
        rusqlite::types::Value::Text(value) => value.parse().map_err(|_| Error::Database),
        _ => Err(Error::Database),
    }
}

fn validate_scope(generation: &str, scope: &str) -> Result<(), Error> {
    if generation.is_empty()
        || generation.len() > MAX_PROVIDER_ID_BYTES
        || scope.is_empty()
        || scope.len() > MAX_SUBSCRIPTION_BYTES
    {
        return Err(Error::InvalidRequest("MMS backfill scope"));
    }
    Ok(())
}

fn validate_id(value: &str, name: &'static str) -> Result<(), Error> {
    crate::history_import::canonical_provider_id(value)
        .map(|_| ())
        .ok_or(Error::InvalidRequest(name))
}

fn stored_id_number(value: &str) -> Result<u64, Error> {
    crate::history_import::stored_provider_id(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use tempfile::TempDir;

    fn outcome_client() -> (TempDir, Client) {
        let directory = TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: directory.path().join("outcome.db"),
                vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        (directory, client)
    }

    #[test]
    fn snapshot_capacity_idle_cuts_do_not_acquire_writer_lock() {
        let fixture = crate::phone_read::idle_lock_test::Fixture::new();
        fixture
            .client
            .record_recovery_snapshot_capacity(Cursor(20), 10)
            .unwrap();
        fixture.idle(|| {
            fixture
                .client
                .record_recovery_snapshot_capacity(Cursor(20), 10)
                .unwrap();
            fixture
                .client
                .record_recovery_snapshot_capacity(Cursor(19), 10)
                .unwrap();
        });
        let before = fixture.version();
        fixture
            .client
            .record_recovery_snapshot_capacity(Cursor(21), 11)
            .unwrap();
        assert_ne!(fixture.version(), before);
        let store = fixture.client.lock().unwrap();
        assert_eq!(
            get_meta(&store.conn, SNAPSHOT_HIGH_WATER_META)
                .unwrap()
                .as_deref(),
            Some("21")
        );
        assert_eq!(
            get_meta(&store.conn, SNAPSHOT_COUNT_META)
                .unwrap()
                .as_deref(),
            Some("11")
        );
        assert_eq!(
            get_meta(&store.conn, SNAPSHOT_ACKS_META)
                .unwrap()
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn local_database_history_and_indexes_are_not_an_absolute_snapshot_byte_measure() {
        assert_eq!(
            classify_recovery_capacity(100, 100, MAX_SNAPSHOT_BYTES + 4096),
            RecoveryCapacity::Reserve
        );
        assert_eq!(
            classify_recovery_capacity(100, RECOVERY_RECORD_BUDGET - 1, 4096),
            RecoveryCapacity::Absolute
        );
    }

    #[test]
    fn live_gap_commit_rejects_its_exclusive_floor_and_accepts_the_next_id() {
        let (_dir, client) = outcome_client();
        client
            .plan_mms_backfill_scans("generation", "scope", "10")
            .unwrap();
        let gap = client
            .plan_mms_backfill_scans("generation", "scope", "600")
            .unwrap()
            .into_iter()
            .find(|plan| plan.phase == MmsBackfillPhase::LiveGap)
            .unwrap();
        let token = gap.live_gap_token.unwrap();

        assert!(
            !client
                .commit_mms_live_gap_page("generation", "scope", &token, None, Some("10"), false)
                .unwrap()
        );
        assert!(
            client
                .commit_mms_live_gap_page("generation", "scope", &token, None, Some("11"), false)
                .unwrap()
        );
    }
    use rusqlite::StatementStatus;

    #[test]
    fn history_reserve_never_overrides_a_real_local_capacity_block() {
        assert_eq!(
            effective_pause(RecoveryCapacity::Reserve, true, false),
            Some(MmsBackfillPause::LocalCapacity)
        );
        assert_eq!(
            effective_pause(RecoveryCapacity::Reserve, false, false),
            Some(MmsBackfillPause::RecoveryCapacity)
        );
        assert_eq!(
            effective_pause(RecoveryCapacity::Absolute, true, false),
            Some(MmsBackfillPause::LocalCapacity)
        );
    }

    #[test]
    fn local_pressure_alone_keeps_its_pause() {
        assert_eq!(
            effective_pause(RecoveryCapacity::Available, true, false),
            Some(MmsBackfillPause::LocalCapacity)
        );
        assert_eq!(
            effective_pause(RecoveryCapacity::Available, false, false),
            None
        );
    }

    #[test]
    fn absolute_capacity_with_media_pressure_stores_local_capacity() {
        let conn = capacity_connection();
        conn.execute(
            "INSERT INTO messages(local_order) VALUES(?)",
            [RECOVERY_RECORD_BUDGET],
        )
        .unwrap();
        assert_eq!(
            refresh_local_pause(&conn, "generation", "scope", 0, None).unwrap(),
            Some(MmsBackfillPause::AbsoluteRecoveryCapacity)
        );
        assert_eq!(
            refresh_local_pause(
                &conn,
                "generation",
                "scope",
                MAX_PENDING_MMS_MEDIA_BYTES,
                Some(MmsBackfillPause::AbsoluteRecoveryCapacity),
            )
            .unwrap(),
            Some(MmsBackfillPause::LocalCapacity)
        );
    }

    fn capacity_connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages(local_order INTEGER NOT NULL);
             CREATE TABLE metadata(k TEXT PRIMARY KEY,v TEXT NOT NULL);
             CREATE TABLE journal(cursor INTEGER PRIMARY KEY,envelope_id TEXT);
             CREATE TABLE outbox(seq INTEGER PRIMARY KEY,envelope_id TEXT NOT NULL,state TEXT NOT NULL DEFAULT 'acknowledged');
             CREATE TABLE mms_acquisitions(state TEXT NOT NULL, acquisition_id TEXT, source_generation TEXT, subscription_id TEXT);
             CREATE TABLE mms_backfill_recheck_state(acquisition_id TEXT PRIMARY KEY,next_due_at_ms INTEGER,failure_count INTEGER,last_reason TEXT);
             CREATE TABLE mms_backfill_scopes(
               source_generation TEXT NOT NULL,
               subscription_id TEXT NOT NULL,
               pause_reason TEXT,
               PRIMARY KEY(source_generation,subscription_id)
             );
             CREATE TABLE mms_backfill_remote_capacity(
               source_generation TEXT NOT NULL,
               subscription_id TEXT NOT NULL,
               storage_full INTEGER NOT NULL,
               PRIMARY KEY(source_generation,subscription_id)
             );
             INSERT INTO mms_backfill_scopes(source_generation,subscription_id) VALUES('generation','scope');
             INSERT INTO mms_backfill_remote_capacity(source_generation,subscription_id,storage_full) VALUES('generation','scope',1);",
        )
        .unwrap();
        record_snapshot_capacity(&conn, 0, 0).unwrap();
        conn
    }

    #[test]
    fn missing_snapshot_probe_keeps_the_old_live_reserve_until_a_cut_arrives() {
        let conn = capacity_connection();
        conn.execute("DELETE FROM metadata WHERE k=?", [SNAPSHOT_HIGH_WATER_META])
            .unwrap();
        conn.execute(
            "INSERT INTO messages(local_order) VALUES(?)",
            [RECOVERY_RECORD_BUDGET - RECOVERY_RECORD_RESERVE],
        )
        .unwrap();
        assert_eq!(
            recovery_capacity(&conn).unwrap(),
            RecoveryCapacity::Absolute
        );
        record_snapshot_capacity(&conn, 90000, 90000).unwrap();
        assert_eq!(recovery_capacity(&conn).unwrap(), RecoveryCapacity::Reserve);
    }

    #[test]
    fn remote_full_with_local_media_full_prefers_local_then_restores_remote() {
        let conn = capacity_connection();

        assert_eq!(
            refresh_local_pause(
                &conn,
                "generation",
                "scope",
                MAX_PENDING_MMS_MEDIA_BYTES,
                Some(MmsBackfillPause::RemoteStorage),
            )
            .unwrap(),
            Some(MmsBackfillPause::LocalCapacity)
        );
        assert_eq!(
            refresh_local_pause(
                &conn,
                "generation",
                "scope",
                0,
                Some(MmsBackfillPause::LocalCapacity)
            )
            .unwrap(),
            Some(MmsBackfillPause::RemoteStorage)
        );
    }

    #[test]
    fn remote_full_with_recovery_full_prefers_recovery() {
        let conn = capacity_connection();
        conn.execute(
            "INSERT INTO messages(local_order) VALUES(?)",
            [RECOVERY_RECORD_BUDGET - RECOVERY_RECORD_RESERVE],
        )
        .unwrap();

        assert_eq!(
            refresh_local_pause(
                &conn,
                "generation",
                "scope",
                0,
                Some(MmsBackfillPause::RemoteStorage),
            )
            .unwrap(),
            Some(MmsBackfillPause::RecoveryCapacity)
        );
    }

    #[test]
    fn absolute_recovery_capacity_is_distinct_from_history_reserve() {
        let conn = capacity_connection();
        conn.execute(
            "INSERT INTO messages(local_order) VALUES(?)",
            [RECOVERY_RECORD_BUDGET],
        )
        .unwrap();

        assert_eq!(
            refresh_local_pause(&conn, "generation", "scope", 0, None).unwrap(),
            Some(MmsBackfillPause::AbsoluteRecoveryCapacity)
        );
    }

    #[test]
    fn known_transport_records_close_live_headroom_before_message_limit() {
        let conn = capacity_connection();
        conn.execute("INSERT INTO messages(local_order) VALUES(?)", [100])
            .unwrap();
        record_snapshot_capacity(&conn, RECOVERY_RECORD_BUDGET, RECOVERY_RECORD_BUDGET - 10)
            .unwrap();
        assert_eq!(
            recovery_capacity(&conn).unwrap(),
            RecoveryCapacity::Absolute
        );

        let lower = capacity_connection();
        lower
            .execute(
                "INSERT INTO messages(local_order) VALUES(?)",
                [RECOVERY_RECORD_BUDGET - RECOVERY_RECORD_RESERVE],
            )
            .unwrap();
        assert_eq!(
            recovery_capacity(&lower).unwrap(),
            RecoveryCapacity::Reserve
        );
    }

    #[test]
    fn superseded_local_notification_history_does_not_exhaust_live_snapshot_capacity() {
        let conn = capacity_connection();
        conn.execute("INSERT INTO messages(local_order) VALUES(100)", [])
            .unwrap();
        conn.execute_batch("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<110000) INSERT INTO journal(cursor,envelope_id) SELECT i,'notification-'||i FROM n;").unwrap();
        record_snapshot_capacity(&conn, 110000, 100).unwrap();
        assert_eq!(known_transport_record_count(&conn).unwrap(), 100);
        assert_eq!(
            recovery_capacity(&conn).unwrap(),
            RecoveryCapacity::Available
        );
        conn.execute(
            "INSERT INTO journal(cursor,envelope_id) VALUES(110001,'new-event')",
            [],
        )
        .unwrap();
        record_recovery_ack(&conn).unwrap();
        assert_eq!(known_transport_record_count(&conn).unwrap(), 102);
        record_snapshot_capacity(&conn, 110002, 101).unwrap();
        assert_eq!(known_transport_record_count(&conn).unwrap(), 101);
    }

    #[test]
    fn due_pending_rechecks_wait_for_the_durable_deadline() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE mms_acquisitions(
               acquisition_id TEXT PRIMARY KEY, source_generation TEXT NOT NULL,
               subscription_id TEXT NOT NULL, provider_message_id TEXT NOT NULL,
               direction TEXT NOT NULL, state TEXT NOT NULL, local_order INTEGER NOT NULL
             );
              CREATE TABLE mms_backfill_recheck_state(
                acquisition_id TEXT PRIMARY KEY, next_due_at_ms INTEGER NOT NULL,
                failure_count INTEGER NOT NULL, last_reason TEXT, completed_recheck_at_ms INTEGER NOT NULL
              );
              CREATE TABLE mms_backfill_recheck_attempts(
                acquisition_id TEXT PRIMARY KEY, attempted_at_ms INTEGER NOT NULL
              );
              INSERT INTO mms_acquisitions VALUES('due','generation','scope','7','incoming','pending',1);
             INSERT INTO mms_backfill_recheck_state VALUES('due',100,1,'part_unavailable',0);",
        )
        .unwrap();

        assert!(
            due_recheck_partition(&conn, "generation", "scope", 99, 32, false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            due_recheck_partition(&conn, "generation", "scope", 100, 32, false)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn verified_completed_outcome_removes_backoff_and_resolves_the_claim() {
        let (_directory, client) = outcome_client();
        let acquisition = client
            .begin_mms_acquisition(MmsAcquisitionInput {
                source: MmsSource {
                    source_generation: "generation".into(),
                    subscription_id: "scope".into(),
                    provider_message_id: "1".into(),
                    provider_thread_id: None,
                },
                direction: Direction::Incoming,
                sender_address: Some("+15555550100".into()),
                recipients: Vec::new(),
                subject: None,
                body: "complete".into(),
                imported: false,
                observed_at_ms: 1,
                provider_read: None,
                transaction_id: None,
            })
            .unwrap();
        client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        let conditions = MmsBackfillRecheckConditions {
            charging: true,
            ..Default::default()
        };
        client
            .record_mms_backfill_recheck_outcome(
                &acquisition.acquisition_id,
                1,
                MmsBackfillRecheckOutcome::TransientFailure,
                conditions,
            )
            .unwrap();
        assert_eq!(
            client
                .mms_backfill_due_rechecks("generation", "scope", 2, conditions)
                .unwrap()
                .requests
                .len(),
            1
        );
        client
            .record_mms_backfill_recheck_outcome(
                &acquisition.acquisition_id,
                3,
                MmsBackfillRecheckOutcome::Verified,
                conditions,
            )
            .unwrap();

        assert!(
            client
                .mms_backfill_due_rechecks("generation", "scope", 4, conditions)
                .unwrap()
                .requests
                .is_empty(),
            "resolving the claim advances the completed sweep"
        );
        assert_eq!(
            client
                .mms_backfill_due_rechecks(
                    "generation",
                    "scope",
                    5,
                    MmsBackfillRecheckConditions {
                        explicit_refresh: true,
                        ..conditions
                    },
                )
                .unwrap()
                .requests
                .len(),
            1
        );
        client
            .record_mms_backfill_recheck_outcome(
                &acquisition.acquisition_id,
                6,
                MmsBackfillRecheckOutcome::Verified,
                conditions,
            )
            .unwrap();

        let store = client.lock().unwrap();
        let (backoff_rows, claim_rows): (i64, i64) = store
            .conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM mms_backfill_recheck_state WHERE acquisition_id=?),
                    (SELECT COUNT(*) FROM mms_backfill_completed_claims WHERE acquisition_id=?)",
                [&acquisition.acquisition_id, &acquisition.acquisition_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((backoff_rows, claim_rows), (0, 0));
    }

    fn sweep_connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE mms_acquisitions(
               acquisition_id TEXT PRIMARY KEY, source_generation TEXT NOT NULL,
               subscription_id TEXT NOT NULL, provider_message_id TEXT NOT NULL,
               direction TEXT NOT NULL, state TEXT NOT NULL, local_order INTEGER NOT NULL UNIQUE
             );",
        )
        .unwrap();
        initialize(&conn).unwrap();
        conn
    }

    fn insert_complete(conn: &Connection, id: &str, provider: &str, direction: &str) {
        conn.execute(
            "INSERT INTO mms_acquisitions(acquisition_id,source_generation,subscription_id,provider_message_id,direction,state,local_order)
             VALUES(?,'generation','scope',?,?,'complete',(SELECT COALESCE(MAX(local_order),0)+1 FROM mms_acquisitions))",
            params![id, provider, direction],
        )
        .unwrap();
    }

    /// Stands in for the host outcome path: resolves claims, then folds the finished batch.
    fn resolve_batch(conn: &Connection, ids: &[&str]) {
        for id in ids {
            conn.execute(
                "DELETE FROM mms_backfill_completed_claims WHERE acquisition_id=?",
                [id],
            )
            .unwrap();
        }
        fold_resolved_completed_batch(conn, "generation", "scope").unwrap();
    }

    fn ids(rows: &[RecheckRow]) -> Vec<&str> {
        rows.iter().map(|row| row.0.as_str()).collect()
    }

    #[test]
    fn completed_sweep_walks_numeric_chronology_with_equal_provider_id_tie() {
        let conn = sweep_connection();
        insert_complete(&conn, "a", "2", "incoming");
        insert_complete(&conn, "b", "10", "incoming");
        insert_complete(&conn, "c", "10", "outgoing");
        insert_complete(&conn, "d", "9", "incoming");

        let first =
            completed_recheck_partition(&conn, "generation", "scope", 0, false, 2, false).unwrap();
        assert_eq!(
            ids(&first),
            ["c", "b"],
            "equal provider ID breaks ties by newest local order"
        );
        resolve_batch(&conn, &["c", "b"]);

        let second =
            completed_recheck_partition(&conn, "generation", "scope", 0, false, 2, false).unwrap();
        assert_eq!(ids(&second), ["d", "a"]);
        resolve_batch(&conn, &["d", "a"]);

        assert!(
            completed_recheck_partition(&conn, "generation", "scope", 0, false, 2, false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unresolved_claims_return_first_and_cursor_waits_for_the_batch() {
        let conn = sweep_connection();
        insert_complete(&conn, "a", "1", "incoming");
        insert_complete(&conn, "b", "2", "incoming");
        insert_complete(&conn, "c", "3", "incoming");

        let batch =
            completed_recheck_partition(&conn, "generation", "scope", 0, false, 2, false).unwrap();
        assert_eq!(ids(&batch), ["c", "b"]);
        // One outcome resolves only its own claim; the cursor must not skip the other row.
        conn.execute(
            "DELETE FROM mms_backfill_completed_claims WHERE acquisition_id='c'",
            [],
        )
        .unwrap();
        let remaining =
            completed_recheck_partition(&conn, "generation", "scope", 0, false, 2, false).unwrap();
        assert_eq!(
            ids(&remaining),
            ["b"],
            "unattempted claims are never discarded"
        );
        resolve_batch(&conn, &["b"]);
        assert_eq!(
            ids(
                &completed_recheck_partition(&conn, "generation", "scope", 0, false, 2, false)
                    .unwrap()
            ),
            ["a"]
        );
    }

    #[test]
    fn completed_keyset_segments_are_index_ordered_and_do_not_rescan_history() {
        let conn = sweep_connection();
        let tx = conn.unchecked_transaction().unwrap();
        for id in 1..=90_000_i64 {
            insert_complete(&tx, &id.to_string(), &id.to_string(), "incoming");
        }
        tx.commit().unwrap();
        let (deep_provider, deep_order): (String, i64) = conn
            .query_row(
                "SELECT provider_message_id,local_order FROM mms_acquisitions
                 WHERE source_generation='generation' AND subscription_id='scope' AND state='complete'
                 ORDER BY length(provider_message_id) DESC,provider_message_id DESC,local_order DESC
                 LIMIT 1 OFFSET 80000",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let deep = SweepPosition {
            length: i64::try_from(deep_provider.len()).unwrap(),
            provider: deep_provider,
            order: deep_order,
        };

        for (scope, cursor) in ["scope", PROVIDER_WIDE_SCOPE]
            .into_iter()
            .flat_map(|scope| [(scope, None), (scope, Some(&deep))])
        {
            for (sql, mut values) in completed_segments("generation", scope, cursor, false) {
                values.push(Value::Integer(MAX_MMS_BACKFILL_RECHECK as i64));
                let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
                let details = plan
                    .query_map(params_from_iter(values.iter()), |row| {
                        row.get::<_, String>(3)
                    })
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert!(
                    details.iter().all(|detail| !detail.contains("TEMP B-TREE")),
                    "{details:?}"
                );
                assert!(
                    details
                        .iter()
                        .any(|detail| detail.contains("mms_acquisitions_completed_sweep")),
                    "{details:?}"
                );

                let mut statement = conn.prepare(&sql).unwrap();
                let rows = statement
                    .query_map(params_from_iter(values.iter()), decode_recheck_row)
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert!(rows.len() <= MAX_MMS_BACKFILL_RECHECK);
                let steps = statement.get_status(StatementStatus::VmStep);
                // Measured ~335 steps at the top and ~340 at offset 80k; a rescan costs far more.
                assert!(steps < 2_000, "steps={steps} cursor={cursor:?}");
            }
        }
    }

    const DUE_AT_MS: i64 = 2 * 60 * 60 * 1000;

    fn recheck_input(provider_id: &str, imported: bool) -> MmsAcquisitionInput {
        MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "generation".into(),
                subscription_id: "scope".into(),
                provider_message_id: provider_id.into(),
                provider_thread_id: None,
            },
            direction: Direction::Incoming,
            sender_address: Some("+15555550100".into()),
            recipients: Vec::new(),
            subject: None,
            body: "recheck".into(),
            imported,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        }
    }

    fn admit_recheck_row(client: &Client, provider_id: &str, imported: bool) -> String {
        client
            .begin_mms_acquisition(recheck_input(provider_id, imported))
            .unwrap()
            .acquisition_id
    }

    fn admit_completed_recheck_row(client: &Client, provider_id: &str, imported: bool) -> String {
        let id = admit_recheck_row(client, provider_id, imported);
        client.complete_mms_acquisition(&id).unwrap();
        id
    }

    /// The measured recovery capacity is at the snapshot ceiling.
    fn record_absolute_capacity(client: &Client) {
        client
            .record_recovery_snapshot_capacity(
                Cursor(RECOVERY_RECORD_BUDGET),
                RECOVERY_RECORD_BUDGET,
            )
            .unwrap();
    }

    fn restore_recovery_capacity(client: &Client) {
        client
            .record_recovery_snapshot_capacity(Cursor(RECOVERY_RECORD_BUDGET + 1), 0)
            .unwrap();
    }

    fn due_recheck_ids(
        client: &Client,
        now_ms: i64,
        conditions: MmsBackfillRecheckConditions,
    ) -> Vec<String> {
        let mut ids: Vec<String> = client
            .mms_backfill_due_rechecks("generation", "scope", now_ms, conditions)
            .unwrap()
            .requests
            .into_iter()
            .map(|request| request.acquisition_id)
            .collect();
        ids.sort();
        ids
    }

    /// Imported rows get seven-digit provider IDs and live rows three-digit ones, so provider
    /// chronology sorts every imported row ahead of every live row in both recheck partitions.
    fn imported_provider_id(number: u32) -> String {
        format!("1000{number:03}")
    }

    /// Recheck backoff rows and attempt rows, each in a stable order.
    type Bookkeeping = (Vec<(String, i64, i64, Option<String>)>, Vec<(String, i64)>);

    fn recheck_bookkeeping(client: &Client) -> Bookkeeping {
        let store = client.lock().unwrap();
        let states = {
            let mut statement = store
                .conn
                .prepare("SELECT acquisition_id,next_due_at_ms,failure_count,last_reason FROM mms_backfill_recheck_state ORDER BY acquisition_id")
                .unwrap();
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let attempts = {
            let mut statement = store
                .conn
                .prepare("SELECT acquisition_id,attempted_at_ms FROM mms_backfill_recheck_attempts ORDER BY acquisition_id")
                .unwrap();
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        (states, attempts)
    }

    /// The rows of a snapshot that belong to `ids`.
    fn bookkeeping_for(bookkeeping: &Bookkeeping, ids: &[String]) -> Bookkeeping {
        (
            bookkeeping
                .0
                .iter()
                .filter(|row| ids.contains(&row.0))
                .cloned()
                .collect(),
            bookkeeping
                .1
                .iter()
                .filter(|row| ids.contains(&row.0))
                .cloned()
                .collect(),
        )
    }

    /// The pending rows the partition returns before any imported-row filter is applied.
    fn unfiltered_pending_head(client: &Client) -> Vec<String> {
        let store = client.lock().unwrap();
        due_recheck_partition(
            &store.conn,
            "generation",
            "scope",
            DUE_AT_MS,
            MAX_MMS_BACKFILL_RECHECK,
            false,
        )
        .unwrap()
        .into_iter()
        .map(|row| row.0)
        .collect()
    }

    /// The completed rows the first sweep batch returns before any imported-row filter is applied.
    fn unfiltered_completed_head(client: &Client) -> Vec<String> {
        let store = client.lock().unwrap();
        completed_batch_rows(
            &store.conn,
            "generation",
            "scope",
            None,
            MAX_MMS_BACKFILL_RECHECK,
            false,
        )
        .unwrap()
        .into_iter()
        .map(|row| row.0)
        .collect()
    }

    fn stored_completed_claims(client: &Client, ids: &[String]) -> i64 {
        let store = client.lock().unwrap();
        ids.iter()
            .map(|id| {
                store
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM mms_backfill_completed_claims WHERE acquisition_id=?",
                        [id.as_str()],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap()
            })
            .sum()
    }

    #[test]
    fn absolute_capacity_rechecks_only_live_pending_rows() {
        let (_directory, client) = outcome_client();
        let imported: Vec<String> = (0..40)
            .map(|number| admit_recheck_row(&client, &imported_provider_id(number), true))
            .collect();
        let mut live: Vec<String> = (200..203)
            .map(|id| admit_recheck_row(&client, &id.to_string(), false))
            .collect();
        // Equal attempt stamps leave provider chronology as the only ordering, so without the
        // imported filter the 32-row budget would fill with imported rows before any live row.
        for id in imported.iter().chain(&live) {
            client
                .record_mms_backfill_recheck_outcome(
                    id,
                    1,
                    MmsBackfillRecheckOutcome::TransientFailure,
                    MmsBackfillRecheckConditions::default(),
                )
                .unwrap();
        }
        live.sort();
        assert!(
            unfiltered_pending_head(&client)
                .iter()
                .all(|id| imported.contains(id)),
            "the fixture must sort every imported row ahead of the live rows"
        );
        record_absolute_capacity(&client);
        let before = recheck_bookkeeping(&client);
        assert_eq!(
            before
                .1
                .iter()
                .filter(|row| imported.contains(&row.0))
                .count(),
            40,
            "each imported row has an attempt stamp"
        );

        assert_eq!(
            due_recheck_ids(&client, DUE_AT_MS, MmsBackfillRecheckConditions::default()),
            live
        );
        assert_eq!(
            recheck_bookkeeping(&client),
            before,
            "excluded and live rows keep their bookkeeping"
        );
    }

    #[test]
    fn imported_pending_rechecks_return_when_capacity_returns() {
        let (_directory, client) = outcome_client();
        let imported: Vec<String> = (100..140)
            .map(|id| admit_recheck_row(&client, &id.to_string(), true))
            .collect();
        for id in 200..203 {
            admit_recheck_row(&client, &id.to_string(), false);
        }
        record_absolute_capacity(&client);
        let conditions = MmsBackfillRecheckConditions::default();
        assert!(
            due_recheck_ids(&client, DUE_AT_MS, conditions)
                .iter()
                .all(|id| !imported.contains(id))
        );

        restore_recovery_capacity(&client);
        let due = due_recheck_ids(&client, DUE_AT_MS, conditions);
        assert_eq!(due.len(), MAX_MMS_BACKFILL_RECHECK);
        assert!(due.iter().any(|id| imported.contains(id)));
    }

    #[test]
    fn absolute_capacity_sweeps_only_live_completed_rows() {
        for conditions in [
            MmsBackfillRecheckConditions {
                charging: true,
                ..Default::default()
            },
            MmsBackfillRecheckConditions {
                explicit_refresh: true,
                ..Default::default()
            },
        ] {
            let (_directory, client) = outcome_client();
            let imported: Vec<String> = (0..40)
                .map(|number| {
                    admit_completed_recheck_row(&client, &imported_provider_id(number), true)
                })
                .collect();
            let mut live: Vec<String> = (200..203)
                .map(|id| admit_completed_recheck_row(&client, &id.to_string(), false))
                .collect();
            live.sort();
            assert!(
                unfiltered_completed_head(&client)
                    .iter()
                    .all(|id| imported.contains(id)),
                "the fixture must sort every imported row ahead of the live rows"
            );
            record_absolute_capacity(&client);

            assert_eq!(
                due_recheck_ids(&client, 1, conditions),
                live,
                "{conditions:?}"
            );
            for id in &live {
                client
                    .record_mms_backfill_recheck_outcome(
                        id,
                        2,
                        MmsBackfillRecheckOutcome::Verified,
                        conditions,
                    )
                    .unwrap();
            }
            assert!(
                due_recheck_ids(&client, 3, conditions)
                    .iter()
                    .all(|id| live.contains(id)),
                "{conditions:?}"
            );

            restore_recovery_capacity(&client);
            let restored = due_recheck_ids(
                &client,
                4,
                MmsBackfillRecheckConditions {
                    explicit_refresh: true,
                    ..conditions
                },
            );
            assert!(
                restored.iter().any(|id| imported.contains(id)),
                "{conditions:?}"
            );
        }
    }

    #[test]
    fn unresolved_imported_claims_stay_stored_and_return_first_when_capacity_returns() {
        let (_directory, client) = outcome_client();
        let imported: Vec<String> = (0..40)
            .map(|number| admit_completed_recheck_row(&client, &imported_provider_id(number), true))
            .collect();
        let mut live: Vec<String> = (200..203)
            .map(|id| admit_completed_recheck_row(&client, &id.to_string(), false))
            .collect();
        live.sort();
        let charging = MmsBackfillRecheckConditions {
            charging: true,
            ..Default::default()
        };

        // Below the ceiling the first batch claims 32 imported rows and leaves them unresolved.
        let claimed = due_recheck_ids(&client, 1, charging);
        assert_eq!(claimed.len(), MAX_MMS_BACKFILL_RECHECK);
        assert!(claimed.iter().all(|id| imported.contains(id)));

        record_absolute_capacity(&client);
        // The unresolved imported claims are filtered out, so the sweep reaches the live rows.
        assert_eq!(due_recheck_ids(&client, 2, charging), live);
        for id in &live {
            client
                .record_mms_backfill_recheck_outcome(
                    id,
                    3,
                    MmsBackfillRecheckOutcome::Verified,
                    charging,
                )
                .unwrap();
        }
        // The live rows are exhausted, so the filtered sweep completes without the imported rows.
        assert!(due_recheck_ids(&client, 4, charging).is_empty());
        assert_eq!(stored_completed_claims(&client, &imported), 32);
        assert_eq!(stored_completed_claims(&client, &live), 0);

        // Once capacity returns, the stored imported claims come back first and can be resolved.
        restore_recovery_capacity(&client);
        let returned = due_recheck_ids(&client, 5, charging);
        assert_eq!(returned, claimed);
        for id in &returned {
            client
                .record_mms_backfill_recheck_outcome(
                    id,
                    6,
                    MmsBackfillRecheckOutcome::Verified,
                    charging,
                )
                .unwrap();
        }
        assert_eq!(stored_completed_claims(&client, &imported), 0);
    }

    #[test]
    fn provider_change_reset_leaves_imported_bookkeeping_untouched() {
        const EARLY_MS: i64 = 60 * 1000;
        let (_directory, client) = outcome_client();
        let imported: Vec<String> = (0..40)
            .map(|number| admit_recheck_row(&client, &imported_provider_id(number), true))
            .collect();
        let live = admit_recheck_row(&client, "200", false);
        // Every row has backoff and an attempt stamp, so the reset has something to clear.
        for id in imported.iter().chain(std::slice::from_ref(&live)) {
            client
                .record_mms_backfill_recheck_outcome(
                    id,
                    1,
                    MmsBackfillRecheckOutcome::TransientFailure,
                    MmsBackfillRecheckConditions::default(),
                )
                .unwrap();
        }
        record_absolute_capacity(&client);
        assert!(
            due_recheck_ids(&client, EARLY_MS, MmsBackfillRecheckConditions::default()).is_empty()
        );
        let before = recheck_bookkeeping(&client);

        let reset = client
            .mms_backfill_due_rechecks(
                "generation",
                "scope",
                EARLY_MS,
                MmsBackfillRecheckConditions {
                    provider_changed: true,
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(
            reset
                .requests
                .iter()
                .map(|request| request.acquisition_id.clone())
                .collect::<Vec<_>>(),
            vec![live.clone()],
            "the live row is reset and returned"
        );
        let after = recheck_bookkeeping(&client);
        assert_eq!(
            bookkeeping_for(&after, &imported),
            bookkeeping_for(&before, &imported),
            "imported backoff and attempt rows are unchanged"
        );
        assert_eq!(
            bookkeeping_for(&after, std::slice::from_ref(&live)).1,
            vec![(live, 0)]
        );
    }

    #[test]
    fn stored_local_pause_masking_absolute_still_selects_only_live_rechecks() {
        let (_directory, client) = outcome_client();
        client
            .plan_mms_backfill_scans("generation", "scope", "10")
            .unwrap();
        for id in 100..140 {
            admit_recheck_row(&client, &id.to_string(), true);
        }
        let live: Vec<String> = (200..203)
            .map(|id| admit_recheck_row(&client, &id.to_string(), false))
            .collect();
        record_absolute_capacity(&client);
        client
            .pause_mms_backfill_for_local_capacity("generation", "scope")
            .unwrap();
        assert_eq!(
            client
                .mms_backfill_status("generation", "scope")
                .unwrap()
                .pause,
            Some(MmsBackfillPause::LocalCapacity)
        );

        let mut expected = live;
        expected.sort();
        assert_eq!(
            due_recheck_ids(&client, DUE_AT_MS, MmsBackfillRecheckConditions::default()),
            expected
        );
    }

    #[test]
    fn replaced_provider_identity_at_absolute_is_admitted_only_as_live() {
        let (_directory, client) = outcome_client();
        client
            .begin_mms_acquisition(MmsAcquisitionInput {
                transaction_id: Some("instance-1".into()),
                ..recheck_input("300", true)
            })
            .unwrap();
        record_absolute_capacity(&client);

        let live = client
            .begin_mms_acquisition(MmsAcquisitionInput {
                transaction_id: Some("instance-2".into()),
                ..recheck_input("300", false)
            })
            .unwrap();
        assert_eq!(live.state, MmsAcquisitionState::Pending);
        assert_eq!(
            due_recheck_ids(&client, DUE_AT_MS, MmsBackfillRecheckConditions::default()),
            vec![live.acquisition_id.clone()]
        );

        // An imported replacement is refused, and the refusal leaves the live row pending.
        assert_eq!(
            client.begin_mms_acquisition(MmsAcquisitionInput {
                transaction_id: Some("instance-3".into()),
                ..recheck_input("300", true)
            }),
            Err(Error::MmsAcquisitionLimit)
        );
        assert_eq!(
            due_recheck_ids(&client, DUE_AT_MS, MmsBackfillRecheckConditions::default()),
            vec![live.acquisition_id]
        );
    }

    #[test]
    fn media_pressure_at_absolute_capacity_pauses_live_plans() {
        let (_directory, client) = outcome_client();
        client
            .plan_mms_backfill_scans("generation", "scope", "10")
            .unwrap();
        record_absolute_capacity(&client);
        {
            let store = client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO attachments(attachment_id,state,media_type,display_name,plaintext_bytes,ciphertext_bytes,ciphertext_sha256,stream_version,file_key)
                     VALUES('media','pending_upload','image/jpeg','photo.jpg',?,1,'digest',1,x'00')",
                    [MAX_PENDING_MMS_MEDIA_BYTES as i64],
                )
                .unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO mms_acquisition_parts(acquisition_id,provider_part_id,attachment_id,position) VALUES('acquisition','part','media',0)",
                    [],
                )
                .unwrap();
        }

        let plans = client
            .plan_mms_backfill_scans("generation", "scope", "600")
            .unwrap();
        let live = plans
            .iter()
            .find(|plan| plan.phase == MmsBackfillPhase::Live)
            .unwrap();
        let recheck = plans
            .iter()
            .find(|plan| plan.phase == MmsBackfillPhase::Recheck)
            .unwrap();
        assert_eq!(live.pause, Some(MmsBackfillPause::LocalCapacity));
        assert!(live.paused);
        assert!(
            plans
                .iter()
                .any(|plan| plan.phase == MmsBackfillPhase::LiveGap && plan.paused)
        );
        assert!(!recheck.paused);
    }
}
