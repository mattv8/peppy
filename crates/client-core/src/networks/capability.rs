//! Records capability publication (ADR §8, A4, B4). Publication runs once per epoch at
//! `run_post_recovery_seal`; the roster gate is a read over the local capability rows.

use super::apply::{self};
use super::payload::NetworkRecordsCapability;
use super::store::LOCAL_CURSOR;
use crate::{Client, Ctx, DeviceId, EnvelopePurpose, Error, PrivatePayload, enqueue, to_i64};
use rusqlite::{Connection, params};

/// Enqueues this device's `network_records_capability` for the active epoch unless it is already
/// published. Idempotent and cheap: one existence check when published.
pub(crate) fn ensure_published(conn: &Connection, ctx: &Ctx) -> Result<(), Error> {
    let Some(epoch) = ctx
        .active_epoch
        .filter(|epoch| ctx.keys.contains_key(epoch))
    else {
        return Ok(());
    };
    let published: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM network_capabilities WHERE device_id=? AND version=1 AND key_epoch=?)",
        params![ctx.device_id.to_string(), epoch],
        |row| row.get(0),
    )?;
    if published {
        return Ok(());
    }
    let payload = PrivatePayload::NetworkRecordsCapability(NetworkRecordsCapability { version: 1 });
    let (_, sequence) = enqueue(conn, ctx, EnvelopePurpose::Event, None, None, &payload)?;
    apply::record(
        conn,
        &payload,
        ctx.device_id,
        to_i64(sequence)?,
        LOCAL_CURSOR,
        epoch,
        false,
    )?;
    Ok(())
}

/// The devices of a roster that have not published a records capability for the active epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkCapabilityStatus {
    pub waiting_devices: Vec<DeviceId>,
}
impl NetworkCapabilityStatus {
    /// True when every device of the roster (and this device) has published the capability.
    pub fn is_ready(&self) -> bool {
        self.waiting_devices.is_empty()
    }
}

impl Client {
    /// Checks which devices of `roster` (non-revoked device ids from the server) and this device
    /// have published version 1 for the active key epoch. A caller whose roster read failed must
    /// not call this as "ready" (B4: fail closed).
    pub fn network_capability_status(
        &self,
        roster: &[DeviceId],
    ) -> Result<NetworkCapabilityStatus, Error> {
        let mut guard = self.lock()?;
        let (conn, ctx) = guard.parts();
        let epoch = ctx
            .active_epoch
            .filter(|epoch| ctx.keys.contains_key(epoch))
            .ok_or(Error::KeysUnavailable)?;
        let mut devices = roster.to_vec();
        if !devices.contains(&ctx.device_id) {
            devices.push(ctx.device_id);
        }
        let mut waiting_devices = Vec::new();
        for device in devices {
            let published: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM network_capabilities WHERE device_id=? AND version>=1 AND key_epoch=?)",
                params![device.to_string(), epoch],
                |row| row.get(0),
            )?;
            if !published {
                waiting_devices.push(device);
            }
        }
        Ok(NetworkCapabilityStatus { waiting_devices })
    }
}
